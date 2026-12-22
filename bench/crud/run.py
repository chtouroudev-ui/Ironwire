#!/usr/bin/env python3
"""Checks and measures the implementations of SPEC.md on this machine.

Usage:
  run.py check [APP ...]     run check.py against each implementation
  run.py bench [APP ...]     check, then measure; writes
                             docs/benchmarks/<date>-crud/

Needs Linux, 4 CPU cores, PostgreSQL server binaries, wrk and oha, and the
implementations built as README.md says. Starts its own PostgreSQL in a
temporary directory; run as root, it runs PostgreSQL as user postgres.

CPU layout: the application alone on core 0, PostgreSQL on cores 1 and 2,
the load generator on core 3.
"""

import argparse
import contextlib
import datetime
import glob
import hashlib
import json
import os
import platform
import shutil
import signal
import socket
import statistics
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
APP_CPU, DB_CPU, LOAD_CPU = "0", "1,2", "3"
PORT, DB_PORT = 18080, 55432
DATABASE = f"postgres://bench:bench@127.0.0.1:{DB_PORT}/bench"
CONNECTIONS = 64
SCENARIOS = ["health", "get", "list", "update", "create"]
FIXED_RATE = 1000

APPS = {
    "node": ["node", "node/server.js"],
    "python": ["python/.venv/bin/python", "python/app.py"],
    "go": ["go/crud"],
    "spring": ["java", "-Xmx512m", "-jar", "spring/target/crud-1.jar"],
    "ironwire": ["ironwire/bench-crud"],
}

# Only these variables reach the applications: this machine's own Java or
# Node settings must not change the result.
CLEAN = {k: os.environ[k] for k in ("PATH", "HOME", "LANG") if k in os.environ}
APP_ENV = CLEAN | {
    "PORT": str(PORT),
    "DATABASE_URL": DATABASE,
    "POOL_SIZE": "10",
    "NODE_ENV": "production",
}
TICKS = os.sysconf("SC_CLK_TCK")


@contextlib.contextmanager
def database():
    bin_dir = sorted(glob.glob("/usr/lib/postgresql/*/bin"))[-1]
    root = tempfile.mkdtemp(prefix="bench-crud-")
    as_user = []
    if os.getuid() == 0:
        shutil.chown(root, "postgres")
        as_user = ["setpriv", "--reuid=postgres", "--regid=postgres", "--init-groups"]
    data = f"{root}/data"
    subprocess.run([*as_user, f"{bin_dir}/initdb", "-D", data, "-U", "postgres", "-A", "trust",
                    "--no-sync", "-E", "UTF8", "--locale=C"],
                   check=True, stdout=subprocess.DEVNULL, cwd=root)
    # synchronous_commit=off: otherwise writes measure this machine's disk.
    settings = {"port": DB_PORT, "listen_addresses": "127.0.0.1", "unix_socket_directories": root,
                "shared_buffers": "256MB", "synchronous_commit": "off", "max_wal_size": "4GB"}
    options = [part for k, v in settings.items() for part in ("-c", f"{k}={v}")]
    log = open(f"{root}/log", "w")
    server = subprocess.Popen(["taskset", "-c", DB_CPU, *as_user, f"{bin_dir}/postgres", "-D", data, *options],
                              stdout=log, stderr=log, cwd=root)
    try:
        for _ in range(200):
            if subprocess.run([f"{bin_dir}/pg_isready", "-q", "-h", "127.0.0.1", "-p", str(DB_PORT)]).returncode == 0:
                break
            time.sleep(0.05)
        psql("postgres", "CREATE ROLE bench LOGIN PASSWORD 'bench'", "CREATE DATABASE bench OWNER bench")
        yield server.pid
    finally:
        server.send_signal(signal.SIGINT)
        server.wait()
        shutil.rmtree(root)


def psql(user, *commands, file=None):
    arguments = [part for c in commands for part in ("-c", c)] + (["-f", file] if file else [])
    db = "bench" if user == "bench" else "postgres"
    subprocess.run(["psql", "-q", "-X", "-v", "ON_ERROR_STOP=1", "-h", "127.0.0.1", "-p", str(DB_PORT),
                    "-U", user, "-d", db, *arguments],
                   check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)


def reset():
    psql("bench", file=f"{HERE}/schema.sql")
    psql("bench", "VACUUM ANALYZE items")
    psql("postgres", "CHECKPOINT")


def ask(path):
    """The first line of the answer, or None if nothing listens yet."""
    try:
        with socket.create_connection(("127.0.0.1", PORT), timeout=5) as s:
            s.sendall(f"GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n".encode())
            return s.recv(4096).split(b"\r\n")[0]
    except OSError:
        return None


def start(app):
    """Starts an application; returns it with the time to its first item."""
    if ask("/health") is not None:
        sys.exit(f"port {PORT} is already in use")
    command = [part if i == 0 and "/" not in part else (f"{HERE}/{part}" if "/" in part else part)
               for i, part in enumerate(APPS[app])]
    begin = time.monotonic()
    process = subprocess.Popen(["taskset", "-c", APP_CPU, *command], env=APP_ENV, cwd=HERE)
    while (line := ask("/items/1")) is None or b" 200" not in line:
        if process.poll() is not None or time.monotonic() - begin > 120:
            process.kill()
            sys.exit(f"{app} did not start: {line}")
        time.sleep(0.002)
    return process, time.monotonic() - begin


def stop(process):
    process.terminate()
    try:
        process.wait(20)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait()


def rss_mib(pid):
    with open(f"/proc/{pid}/status") as f:
        return next(int(line.split()[1]) / 1024 for line in f if line.startswith("VmRSS"))


def cpu_seconds(pid):
    with open(f"/proc/{pid}/stat") as f:
        fields = f.read().rsplit(")", 1)[1].split()
    return (int(fields[11]) + int(fields[12])) / TICKS


def busy(cpus):
    """Busy seconds so far, summed over some cores."""
    names = {f"cpu{c}" for c in cpus.split(",")}
    total = 0
    with open("/proc/stat") as f:
        for line in f:
            name, *values = line.split()
            if name in names:
                user, nice, system, _idle, _wait, irq, softirq = map(int, values[:7])
                total += user + nice + system + irq + softirq
    return total / TICKS


def wrk(scenario, seconds, seed):
    out = subprocess.run(
        ["taskset", "-c", LOAD_CPU, "wrk", "-t1", f"-c{CONNECTIONS}", f"-d{seconds}s", "--timeout", "10s",
         "-s", f"{HERE}/wrk.lua", f"http://127.0.0.1:{PORT}", "--", scenario, str(seed)],
        check=True, capture_output=True, text=True, env=CLEAN).stdout
    return json.loads(next(line[7:] for line in out.splitlines() if line.startswith("RESULT ")))


def warm_up(scenario, options, round_):
    """Loads until the rate stops growing; returns the rate of each window.

    A fixed time would not be fair: on one core the JVM is still compiling
    minutes after the others are steady. Steady means that the last three
    windows gained less than 2% on the best one before them.
    """
    rates = []
    while len(rates) * options.window < options.max_warm:
        result = wrk(scenario, options.window, 1000 * (round_ + 1) + len(rates))
        rates.append(result["requests"] / result["seconds"])
        if len(rates) > 3 and max(rates[-3:]) < 1.02 * max(rates[:-3]):
            break
    return rates


def fixed_rate(seconds):
    """Latency at a rate every application can hold, from the time each request was due."""
    out = subprocess.run(
        ["taskset", "-c", LOAD_CPU, "oha", "--no-tui", "--output-format", "json", "-c", str(CONNECTIONS),
         "-q", str(FIXED_RATE), "--latency-correction", "-z", f"{seconds}s", "--rand-regex-url",
         f"http://127.0.0.1:{PORT}/items/[1-9][0-9]{{3}}"],
        check=True, capture_output=True, text=True, env=CLEAN).stdout
    result = json.loads(out)
    codes = result["statusCodeDistribution"]
    good = codes.pop("200", 0)
    # requests still in flight when the time is up are cut by oha itself
    errors = {k: v for k, v in result["errorDistribution"].items() if "deadline" not in k}
    return {
        "requests": good, "rps": good / seconds,
        **{f"{p}_us": result["latencyPercentiles"][p] * 1e6 for p in ("p50", "p90", "p99")},
        "max_us": result["summary"]["slowest"] * 1e6,
        "bad_status": sum(codes.values()), "socket_errors": sum(errors.values()),
    }


def measured(pid, run):
    begin, app, db, load = time.monotonic(), cpu_seconds(pid), busy(DB_CPU), busy(LOAD_CPU)
    result = run()
    elapsed = time.monotonic() - begin
    app = cpu_seconds(pid) - app
    return result | {
        "app_cpu": app / elapsed,
        "db_cpu": (busy(DB_CPU) - db) / elapsed / len(DB_CPU.split(",")),
        "load_cpu": (busy(LOAD_CPU) - load) / elapsed,
        "cpu_us_per_request": app * 1e6 / max(result["requests"], 1),
    }


def check(app):
    reset()
    process, _ = start(app)
    try:
        done = subprocess.run([sys.executable, f"{HERE}/check.py", f"http://127.0.0.1:{PORT}"],
                              capture_output=True, text=True)
    finally:
        stop(process)
    print(f"{app}: {done.stdout.strip()}{done.stderr}", flush=True)
    return done.returncode == 0


def bench(app, round_, options, save):
    reset()
    process, _ = start(app)
    try:
        time.sleep(2)
        save({"scenario": "idle", "rss_mib": rss_mib(process.pid)})
        for scenario in SCENARIOS:
            rates = warm_up(scenario, options, round_)
            save({"scenario": f"warm-{scenario}", "window_seconds": options.window, "rps": rates})
            result = measured(process.pid, lambda: wrk(scenario, options.measure, round_))
            result["rps"] = result["requests"] / result["seconds"]
            save({"scenario": scenario, "rss_mib": rss_mib(process.pid)} | result)
            if scenario == "get":
                result = measured(process.pid, lambda: fixed_rate(options.measure))
                save({"scenario": "get-fixed-rate", "rss_mib": rss_mib(process.pid)} | result)
    finally:
        stop(process)


def version(*command):
    done = subprocess.run(command, capture_output=True, text=True, env=CLEAN, cwd=HERE)
    return (done.stdout or done.stderr).splitlines()[0]


def sha256(path):
    with open(f"{HERE}/{path}", "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def machine(options, apps):
    with open("/proc/cpuinfo") as f:
        cpu = next(line.split(":")[1].strip() for line in f if line.startswith("model name"))
    # Ironwire is built on another machine, so say which files were measured.
    built = {name: sha256(f"ironwire/{name}") for name in ("bench-crud", "libironwire_core.so")}
    return ({"ironwire": built} if "ironwire" in apps else {}) | {
        "date": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
        "commit": version("git", "describe", "--always", "--dirty"),
        "cpu": cpu, "cores": os.cpu_count(), "kernel": platform.release(),
        "node": version("node", "--version"), "python": version("python/.venv/bin/python", "--version"),
        "go": version("go", "version"), "java": version("java", "-version"),
        "postgres": version("psql", "--version"), "oha": version("oha", "--version"),
        "wrk": version("wrk", "-v"),
        "connections": CONNECTIONS, "fixed_rate": FIXED_RATE, "rounds": options.rounds,
        "window_seconds": options.window, "max_warm_seconds": options.max_warm, "measure_seconds": options.measure, "starts": options.starts,
    }


def complete_rounds(path, apps, options):
    """The start times and the rounds that every application finished, and the next round."""
    with open(path) as f:
        rows = [json.loads(line) for line in f]
    starts = [r for r in rows if r["scenario"] == "start"]
    if len(starts) != options.starts * len(apps):
        sys.exit("stopped before its first round: start again instead")
    ends = {(r["round"], r["app"]) for r in rows if r["scenario"] == SCENARIOS[-1]}
    first = next((n for n in range(options.rounds) if any((n, app) not in ends for app in apps)), options.rounds)
    return starts + [r for r in rows if r["scenario"] != "start" and r["round"] < first], first


def summary(rows, apps, out):
    """Medians over the rounds, with the lowest and highest rate."""
    def values(app, scenario, key):
        return [r[key] for r in rows if r["app"] == app and r["scenario"] == scenario]

    lines = []
    for scenario in SCENARIOS + ["get-fixed-rate"]:
        lines += [f"\n### {scenario}\n",
                  "| App | Requests/s (min to max) | p50 ms | p99 ms | CPU µs/request | App CPU | DB CPU | Load CPU | Errors |",
                  "|---|---|---|---|---|---|---|---|---|"]
        for app in apps:
            m = {k: statistics.median(values(app, scenario, k))
                 for k in ("rps", "p50_us", "p99_us", "cpu_us_per_request", "app_cpu", "db_cpu", "load_cpu")}
            rates = values(app, scenario, "rps")
            errors = sum(values(app, scenario, "bad_status") + values(app, scenario, "socket_errors"))
            lines.append(
                f"| {app} | {m['rps']:,.0f} ({min(rates):,.0f} to {max(rates):,.0f}) | {m['p50_us'] / 1000:.2f} "
                f"| {m['p99_us'] / 1000:.2f} | {m['cpu_us_per_request']:.0f} | {m['app_cpu']:.0%} "
                f"| {m['db_cpu']:.0%} | {m['load_cpu']:.0%} | {errors} |")
    lines += ["\n### Warm-up of `get`, the first database scenario after a start\n",
              "| App | First window, requests/s | Steady after, s (min to max) |", "|---|---|---|"]
    for app in apps:
        curves = values(app, "warm-get", "rps")
        window = values(app, "warm-get", "window_seconds")[0]
        # the first window within 5% of the best one
        steady = [window * next(i for i, x in enumerate(c) if x > 0.95 * max(c)) for c in curves]
        lines.append(f"| {app} | {statistics.median(c[0] for c in curves):,.0f} "
                     f"| {statistics.median(steady):.0f} ({min(steady)} to {max(steady)}) |")
    lines += ["\n### Start and memory\n",
              "| App | Start to first item, ms (min to max) | Memory at rest, MiB | Memory after load, MiB |",
              "|---|---|---|---|"]
    for app in apps:
        starts = [1000 * s for s in values(app, "start", "seconds")]
        lines.append(f"| {app} | {statistics.median(starts):,.0f} ({min(starts):,.0f} to {max(starts):,.0f}) "
                     f"| {statistics.median(values(app, 'idle', 'rss_mib')):.0f} "
                     f"| {statistics.median(values(app, SCENARIOS[-1], 'rss_mib')):.0f} |")
    text = "\n".join(lines) + "\n"
    with open(f"{out}/summary.md", "w") as f:
        f.write(text)
    print(text)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("mode", choices=["check", "bench"])
    parser.add_argument("apps", nargs="*", metavar="APP", help=", ".join(APPS))
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--window", type=int, default=10, help="seconds per warm-up window")
    parser.add_argument("--max-warm", type=int, default=300, help="most seconds of warm-up per scenario")
    parser.add_argument("--measure", type=int, default=15, help="seconds measured")
    parser.add_argument("--starts", type=int, default=10, help="starts timed per application")
    parser.add_argument("--out", help="default: docs/benchmarks/<date>-crud")
    parser.add_argument("--resume", metavar="DIR",
                        help="finish a stopped run: keeps its complete rounds, does the others again; "
                             "give the same applications and options")
    options = parser.parse_args()
    apps = options.apps or list(APPS)
    if unknown := set(apps) - set(APPS):
        parser.error(f"unknown: {', '.join(unknown)}")

    with database():
        if not all([check(app) for app in apps]):
            sys.exit("an implementation is wrong; nothing measured")
        if options.mode == "check":
            return
        info = machine(options, apps)
        out = options.resume or options.out or f"{HERE}/../../docs/benchmarks/{info['date'][:10]}-crud"
        rows, first = [], 0
        if options.resume:
            with open(f"{out}/machine.json") as f:
                before = json.load(f)
            rows, first = complete_rounds(f"{out}/raw.jsonl", apps, options)
            info = before | {"resumed": info | {"first_round": first}}
        else:
            os.makedirs(out)
        with open(f"{out}/machine.json", "w") as f:
            json.dump(info, f, indent=2)
        with open(f"{out}/raw.jsonl", "w") as raw:
            raw.writelines(json.dumps(row) + "\n" for row in rows)
            raw.flush()

            def saver(app, round_):
                def save(row):
                    row = {"app": app, "round": round_} | row
                    rows.append(row)
                    raw.write(json.dumps(row) + "\n")
                    raw.flush()
                    print(row, flush=True)
                return save

            reset()
            for n in range(0 if options.resume else options.starts):
                for app in apps:
                    process, seconds = start(app)
                    stop(process)
                    saver(app, n)({"scenario": "start", "seconds": seconds})
            for n in range(first, options.rounds):
                shift = n % len(apps)  # not always the same one first
                for app in apps[shift:] + apps[:shift]:
                    bench(app, n, options, saver(app, n))
        summary(rows, apps, out)


if __name__ == "__main__":
    main()
