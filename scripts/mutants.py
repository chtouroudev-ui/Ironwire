#!/usr/bin/env python3
"""Runs the planted bugs of the proof work against the tests and the fuzzer.

Every bug that the checker rejected while a crate was proven (each PR names
its own) is planted again here, one at a time, in a copy of the repository
whose crates are built with `proved = False`, so that nothing stops it from
compiling. Then three things that do not read the proofs run against it:

  tests    `bazel test //crates/...`, the crates' own #[test] functions;
  conform  bench/rust/src/bin/conform.rs, the RFC 9112 cases, against the
           experimental server (server/) built with the bug;
  fuzz     bench/rust/src/bin/fuzz.rs, the mutation fuzzer, against the same
           server, with a fixed seed.

A bug counts as caught by a tool when that tool's answer differs from its
answer on the unmodified code: a test fails, a conformance case changes, or
the fuzzer reports a failure, a looser answer than httparse, or a dead
server. Unproven test code.

Usage, from the root of a scratch copy (it edits files in place):
  scripts/mutants.py OUT_DIR [CASES] [ONLY_IDS]
Needs bazel (with user.bazelrc) and the bench/rust binaries built. With
IW_EXEC set (such as `docker exec -w /dir builder`), every command runs
through it, while the files are edited here.
"""

import json
import os
import re
import shlex
import subprocess
import sys
import time

# id, file, old text, new text, which occurrence (0 = every one, or a tuple), origin, what
MUTANTS = [
    ("RL1", "crates/request_line/src/lib.rt", "| b'|' | b'~')", "| b'|')", 1, "PR 3", "method: `~` no longer a token character"),
    ("RL2", "crates/request_line/src/lib.rt", "b == b' ' && n > 0", "b == b' ' && n >= 0", 1, "PR 3", "method: empty method accepted"),
    ("RL3", "crates/request_line/src/lib.rt", "b >= 0x21 && b <= 0x7E", "b >= 0x21 && b <= 0x7F", 1, "PR 4", "target: DEL accepted"),
    ("RL4", "crates/request_line/src/lib.rt", "minor == b'0'", "minor == b'2'", 1, "PR 5", "version: HTTP/1.2 instead of HTTP/1.0 uses Http10"),
    ("RL5", "crates/request_line/src/lib.rt", "if buf.len() >= MAX_LINE {", "if buf.len() > MAX_LINE {", 1, "PR 6", "line limit: > instead of >="),
    ("RL6", "crates/request_line/src/lib.rt", "&after_method[t + 1..]", "&after_method[t + 2..]", 1, "PR 6 (adapted)", "version read one byte too far"),
    ("RL7", "crates/request_line/src/lib.rt", "if b == b'?' {", "if b == b'#' {", 1, "PR 9", "path split on # instead of ?"),
    ("HD1", "crates/headers/src/lib.rt", "(b >= 0x21 && b <= 0x7E) || b >= 0x80", "(b >= 0x21 && b <= 0x7F) || b >= 0x80", 1, "PR 13", "value: DEL accepted (byte by byte)"),
    ("HD2", "crates/headers/src/lib.rt", "} else if is_ows(b) {", "} else if is_ows(b) {\n            last = i + 1;", 1, "PR 13", "value: trailing spaces kept"),
    ("HD3", "crates/headers/src/lib.rt", "MAX_FIELDS: usize = 100", "MAX_FIELDS: usize = 101", 1, "PR 14", "101 fields allowed"),
    ("HD4", "crates/headers/src/lib.rt", "End::Found => return Block::Complete(n, pos + 2),", "End::Found => return Block::Complete(n, pos + 1),", 1, "PR 14", "block end one byte short"),
    ("HD5", "crates/headers/src/lib.rt", "u8x16::splat(127)", "u8x16::splat(126)", 1, "PR 34", "SIMD: compare with 126 instead of 127"),
    ("HD6", "crates/headers/src/lib.rt", "None => pos += 16,", "None => pos += 15,", 1, "PR 34", "SIMD: step 15 bytes instead of 16"),
    ("RQ1", "crates/request/src/lib.rt", "let start = m + t + 12;", "let start = m + t + 11;", 1, "PR 16", "header block starts one byte early"),
    ("RQ2", "crates/request/src/lib.rt", "Version::Http10 => Request::Invalid(RequestError::BadFraming),\n            Version::Http11 => match", "Version::Http10 | Version::Http11 => match", 1, "PR 23", "Transfer-Encoding accepted in HTTP/1.0"),
    ("BD1", "crates/body/src/lib.rt", "acc <= MAX_LENGTH / 10", "acc <= MAX_LENGTH / 9", 1, "PR 19", "Content-Length bound / 9 instead of / 10"),
    ("BD2", "crates/body/src/lib.rt", "_ => Framing::Invalid,", "_ => acc,", 1, "PR 20", "second Content-Length ignored"),
    ("BD3", "crates/body/src/lib.rt", "pos += h + n + 2;", "pos += h + n + 1;", 1, "PR 22", "one byte too few skipped after a chunk"),
    ("BD4", "crates/body/src/lib.rt", "acc <= 0x0FFF_FFFF_FFFF_FFFF", "acc <= 0x1FFF_FFFF_FFFF_FFFF", 1, "PR 22", "chunk size bound looser (overflow)"),
    ("BD5", "crates/body/src/lib.rt", "(b >= 32 && b <= 126) || b == 9", "(b >= 32 && b <= 126) || b == 9 || b == 10", 1, "PR 63", "LF allowed in a chunk extension"),
    ("BD6", "crates/body/src/lib.rt", "!(ext_byte(b) && i < MAX_SIZE_LINE)", "!ext_byte(b)", 1, "PR 63", "4096-byte chunk line limit dropped"),
    ("RT1", "crates/router/src/lib.rt", "if qs == 0 {\n                return Route::NoMatch;", "if false {\n                return Route::NoMatch;", 1, "PR 26", "empty parameter segment matches"),
    ("RT2", "crates/router/src/lib.rt", "if !(starts_with(p, b'/') && starts_with(q, b'/')) {\n            return Route::NoMatch;", "if !starts_with(p, b'/') {\n            return Route::NoMatch;", 1, "PR 26", "the path's / not checked"),
    ("RT3", "crates/router/src/lib.rt", "return Param::At(j + 1, qs);", "return Param::At(j + 1, qs + 1);", 1, "PR 26", "parameter one byte too long"),
    ("RT4", "crates/router/src/lib.rt", "                    seen = true;", "", (1, 2), "PR 27", "405 flag dropped"),
    ("RT5", "crates/router/src/lib.rt", "return Dispatch::Found(idx, pos + m + 1, l - m - 1);", "return Dispatch::Found(idx, pos + m + 2, l - m - 1);", 0, "PR 27", "pattern returned one byte off"),
    ("RT6", "crates/router/src/lib.rt", "d != 0 && (slash || d != b'/')", "(slash || d != b'/')", 1, "PR 28", "NUL accepted in a parameter"),
    ("RT7", "crates/router/src/lib.rt", "hex_value(a) * 16 + hex_value(b), 3)", "hex_value(a) * 16 + hex_value(b), 2)", 1, "PR 28", "%XX read with width 2"),
    ("RT8", "crates/router/src/lib.rt", "return Query::At(pos + vs, p - vs);", "return Query::At(pos + vs, p - vs + 1);", 1, "PR 29", "query value one byte too long"),
    ("RT9", "crates/router/src/lib.rt", "k += 4;", "k += 3;", 1, "PR 37", "index stepped by 3 slots instead of 4"),
    ("RT10", "crates/router/src/lib.rt", "if m < l && s == want {", "if m < l && s != want {", 1, "PR 37", "index filter inverted"),
    ("RT11", "crates/router/src/lib.rt", "        return Seg::Same(i);\n    }\n    Seg::Differ\n}", "        return Seg::Same(i);\n    }\n    Seg::Same(i)\n}", 1, "PR 76", "path segment may go on after the pattern's"),
    ("RT12", "crates/router/src/lib.rt", "                j += 1 + k;", "                j += k;", 1, "PR 76", "offset one byte short after a literal segment"),
    ("RS1", "crates/response/src/lib.rt", "    out.push(b'\\r');\n    out.push(b'\\n');\n    true\n}", "    out.push(b'\\r');\n    out.push(b'\\r');\n    true\n}", 1, "PR 40", "header line ends with \\r\\r"),
    ("RS2", "crates/response/src/lib.rt", "&& starts_vchar(value) && ends_vchar(value)", "&& starts_vchar(value)", 1, "PR 40", "ends_vchar check dropped"),
    ("RS3", "crates/response/src/lib.rt", "(code / 10 % 10)", "(code / 10)", 0, "PR 41", "status code / 10 instead of / 10 % 10"),
    ("RS4", "crates/response/src/lib.rt", "digits[fuel - 1] = b'0' + (m % 10) as u8;", "digits[fuel - 1] = b'0' + ((m + 1) % 10) as u8;", 1, "PR 88", "put_decimal: a digit off by one"),
    ("CN1", "crates/connection/src/lib.rt", 'Version::Http10 => has_option(block, count, b"keep-alive"),', "Version::Http10 => true,", 1, "PR 42", "HTTP/1.0 always kept open"),
    ("CN2", "crates/connection/src/lib.rt", "pos += n + 1;", "pos += n;", 1, "PR 42", "list loop: pos += n"),
    ("LC1", "crates/lifecycle/src/lib.rt", "n >= MAX_REQUESTS - 1", "n >= MAX_REQUESTS", 1, "PR 47", "off by one in last"),
    ("JS1", "crates/json/src/lib.rt", "} else if st == 1 {\n        if c == b'0' { 2 }", "} else if st == 1 {\n        if c == b'0' { 9 }", 1, "PR 44", "number: -0 refused"),
    ("JS2", "crates/json/src/lib.rt", "st == 2 || st == 3 || st == 5 || st == 8", "st == 2 || st == 3 || st == 4 || st == 5 || st == 8", 1, "PR 44", "number: ends right after the ."),
    ("JS3", "crates/json/src/lib.rt", "if in_range(160, 191, c) { 7 }", "if in_range(128, 191, c) { 7 }", 1, "PR 45", "string: overlong E0 80..9F accepted"),
    ("JS4", "crates/json/src/lib.rt", "} else if c < 32 {", "} else if c < 31 {", 1, "PR 45", "string: raw 0x1F accepted"),
    ("JS5", "crates/json/src/lib.rt", "if s % 2 == 0 { 1 } else { 0 }", "if s % 2 == 0 { 1 } else { 1 }", 1, "PR 46", "] closes an object"),
    ("JS6", "crates/json/src/lib.rt", "else { s % 2147483648 * 2 }", "else { s % 2147483648 * 2 + 1 }", 1, "PR 46", "[ pushed as an object"),
    ("JS7", "crates/json/src/lib.rt", "return st == 5 && d == 0;", "return st == 5;", 1, "PR 46", "accepted with containers open"),
    ("CF1", "crates/config/src/lib.rt", "if is_sp(c) { 6 } else { 99 }", "if is_sp(c) { 6 } else if is_val(c) { 5 } else { 99 }", 2, "PR 48", "space accepted inside a value"),
    ("CF2", "crates/config/src/lib.rt", "kl == key.len()", "kl >= key.len()", 1, "PR 48", "key length >= instead of =="),
    ("AL1", "crates/accesslog/src/lib.rt", "87 + n", "55 + n", 1, "PR 49", "upper-case hex in escapes"),
    ("PT1", "crates/paths/src/lib.rt", "if name_byte(c) && c != b'.' { 1 }", "if name_byte(c) { 1 }", 1, "PR 55", ". allowed right after /"),
]

ADDRESS = "127.0.0.1:18191"
SEED = "11400714819323198485"


PREFIX = os.environ.get("IW_EXEC", "")


def run(cmd, timeout):
    if PREFIX:
        cmd = PREFIX + " sh -c " + shlex.quote(cmd)
    try:
        p = subprocess.run(cmd, shell=True, capture_output=True, text=True, timeout=timeout)
        return p.returncode, p.stdout + p.stderr
    except subprocess.TimeoutExpired as e:
        return "timeout", (e.stdout or b"").decode(errors="replace") if isinstance(e.stdout, bytes) else (e.stdout or "")


def apply(m):
    ident, path, old, new, which = m[:5]
    text = open(path, encoding="utf-8").read()
    count = text.count(old)
    picks = which if isinstance(which, tuple) else (range(1, count + 1) if which == 0 else (which,))
    if count == 0 or max(picks) > count:
        raise SystemExit(f"{ident}: text not found in {path}")
    starts, at = [], -1
    for _ in range(count):
        at = text.index(old, at + 1)
        starts.append(at)
    changed = text
    for k in sorted(picks, reverse=True):
        at = starts[k - 1]
        changed = changed[:at] + new + changed[at + len(old):]
    open(path, "w", encoding="utf-8").write(changed)
    return text


def unprove():
    for crate in os.listdir("crates"):
        build = f"crates/{crate}/BUILD.bazel"
        if not os.path.exists(build):
            continue
        text = open(build, encoding="utf-8").read()
        if "proved = False" in text:
            continue
        text = re.sub(r"(rattle_(library|test)\(\n)", r"\1    proved = False,\n", text)
        open(build, "w", encoding="utf-8").write(text)


def tests():
    code, out = run("bazel test --jobs=4 --keep_going //crates/... 2>&1", 3600)
    failed = sorted(set(re.findall(r"(//crates/\S+)\s+(?:FAILED|TIMEOUT|NO STATUS)", out)))
    if code not in (0, 3) and not failed:
        failed = [f"build failed ({code})"]
    return failed, out


def serve():
    code, out = run("bazel build -c opt --jobs=4 //server 2>&1", 3600)
    if code != 0:
        return None, out
    binary = run("bazel cquery -c opt --output=files //server 2>/dev/null | head -1", 600)[1].strip()
    run(f"({binary} {ADDRESS} threads >/dev/null 2>&1 & echo $! > /tmp/iw-mutant-server.pid)", 60)
    time.sleep(1)
    return True, ""


def alive():
    return run("kill -0 $(cat /tmp/iw-mutant-server.pid)", 60)[0] == 0


def stop():
    run("kill -9 $(cat /tmp/iw-mutant-server.pid); sleep 0.5", 60)


def conform():
    code, out = run(f"bench/rust/target/release/conform {ADDRESS}", 600)
    lines = sorted(l.strip() for l in out.splitlines() if l.startswith("NOT MET"))
    return lines, out


def fuzz(cases):
    code, out = run(f"bench/rust/target/release/fuzz {ADDRESS} {cases} 4 {SEED}", 1800)
    keep = sorted(l.strip() for l in out.splitlines() if l.strip().startswith(("looser", "failures", "server")) or "FAIL" in l)
    return code, keep, out


def detect(cases):
    result = {}
    failed, _ = tests()
    result["tests"] = failed
    proc, log = serve()
    if proc is None:
        result["server"] = "build failed"
        return result
    try:
        result["conform"], _ = conform()
        code, keep, _ = fuzz(cases)
        result["fuzz_status"] = code
        result["fuzz"] = keep
        result["alive"] = alive()
    finally:
        stop()
    return result


def main():
    out = sys.argv[1]
    cases = int(sys.argv[2]) if len(sys.argv) > 2 else 50000
    only = set(sys.argv[3].split(",")) if len(sys.argv) > 3 else None
    os.makedirs(out, exist_ok=True)
    unprove()
    results = {}
    path = os.path.join(out, "results.json")
    if os.path.exists(path):
        results = json.load(open(path))
    if "baseline" not in results:
        results["baseline"] = detect(cases)
        json.dump(results, open(path, "w"), indent=1)
    base = results["baseline"]
    print("baseline", json.dumps(base), flush=True)
    for m in MUTANTS:
        if (only and m[0] not in only) or m[0] in results:
            continue
        original = apply(m)
        try:
            r = detect(cases)
        finally:
            open(m[1], "w", encoding="utf-8").write(original)
        r["caught_by_tests"] = bool(r.get("tests"))
        r["caught_by_conform"] = "conform" in r and r["conform"] != base["conform"]
        r["caught_by_fuzz"] = "fuzz" in r and (r["fuzz"] != base["fuzz"] or r["fuzz_status"] != base["fuzz_status"] or not r["alive"])
        r["origin"], r["what"] = m[5], m[6]
        results[m[0]] = r
        json.dump(results, open(path, "w"), indent=1)
        print(m[0], json.dumps(r), flush=True)


if __name__ == "__main__":
    main()
