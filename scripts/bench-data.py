#!/usr/bin/env python3
"""Compares two builds of framework/examples/bench-crud on this machine, in turn.

Usage, from anywhere:
  scripts/bench-data.py BEFORE AFTER OUT.jsonl [--rounds 4] [--warm 1]
      [--seconds 4] [--connections 64] [--pool 10]
BEFORE and AFTER are directories with `bench-crud` and the
`libironwire_core.so` that it was built with, if it was built before that was
inside the program. Writes each measurement to
OUT.jsonl and prints the medians.

It uses the table, the requests and the PostgreSQL of bench/crud/run.py, and
needs what that needs, but for `oha`. The application has core 0, PostgreSQL
cores 2 and 4 and `wrk` core 6: on a processor with two threads per core,
where 0 and 1 are the same core, each is alone on its own.
"""

import argparse
import json
import os
import statistics
import sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "../bench/crud"))
import run  # noqa: E402

parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
parser.add_argument("before")
parser.add_argument("after")
parser.add_argument("out")
for name, value in {"rounds": 4, "warm": 1, "seconds": 4, "connections": 64, "pool": 10}.items():
    parser.add_argument(f"--{name}", type=int, default=value)
options = parser.parse_args()

run.APP_CPU, run.DB_CPU, run.LOAD_CPU = "0", "2,4", "6"
run.CONNECTIONS = options.connections
run.APP_ENV["POOL_SIZE"] = str(options.pool)
# run.py takes the programs relative to its own directory.
directories = {"before": options.before, "after": options.after}
programs = {name: os.path.relpath(f"{path}/bench-crud", run.HERE) for name, path in directories.items()}
run.APPS = {name: [path] for name, path in programs.items()}

rows = []
with run.database(), open(options.out, "w") as out:
    out.write(json.dumps({
        "sha256": {name: run.sha256(path) for name, path in programs.items()}, **vars(options),
        "cpu": next(line.split(":")[1].strip() for line in open("/proc/cpuinfo") if line.startswith("model name")),
        "postgres": run.version("psql", "--version"),
        "cores": {"app": run.APP_CPU, "database": run.DB_CPU, "load": run.LOAD_CPU}}) + "\n")
    for n in range(options.rounds):
        for app in (["before", "after"], ["after", "before"])[n % 2]:
            run.reset()
            run.APP_ENV["LD_LIBRARY_PATH"] = os.path.abspath(directories[app])
            process, _ = run.start(app)
            for scenario in run.SCENARIOS:
                run.wrk(scenario, options.warm, 100 + n)
                result = run.measured(process.pid, lambda: run.wrk(scenario, options.seconds, n))
                rows.append({"app": app, "round": n, "scenario": scenario,
                             "rps": result["requests"] / result["seconds"]} | result)
                out.write(json.dumps(rows[-1]) + "\n")
            run.stop(process)

print("| Scenario | Before, requests/s (min to max) | After | Change | p50 ms | p99 ms | CPU µs/request | Errors |")
print("|---|---|---|---|---|---|---|---|")
for scenario in run.SCENARIOS:
    def values(app, key):
        return [r[key] for r in rows if r["app"] == app and r["scenario"] == scenario]

    def median(app, key):
        return statistics.median(values(app, key))

    def rate(app):
        return f"{median(app, 'rps'):,.0f} ({min(values(app, 'rps')):,.0f} to {max(values(app, 'rps')):,.0f})"

    def both(key, unit, digits):
        return " → ".join(f"{median(app, key) / unit:.{digits}f}" for app in run.APPS)

    errors = sum(sum(values(app, key)) for app in run.APPS for key in ("bad_status", "socket_errors"))
    print(f"| {scenario} | {rate('before')} | {rate('after')} | {median('after', 'rps') / median('before', 'rps') - 1:+.0%} "
          f"| {both('p50_us', 1000, 2)} | {both('p99_us', 1000, 2)} | {both('cpu_us_per_request', 1, 1)} | {errors} |")
