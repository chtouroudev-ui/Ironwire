#!/usr/bin/env python3
"""Writes the request-head corpus and the Rattle tests generated from it.

Run from the repository root: python3 scripts/gen_heads.py

- corpus/heads/valid/NNN.bin and corpus/heads/invalid/NNN.bin hold one
  request head each (request line, header block), as raw bytes.
  corpus/heads/expected.tsv gives the answer for each file.
- crates/request/src/corpus.rt holds one test per group of inputs.

The expected answers come from `expect` below, an independent Python
reading of docs/spec-request-line.md and docs/spec-headers.md. The Rattle
tests check that the proven parser agrees on every input, and that every
strict prefix of a valid head is Partial.
"""

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from gen_corpus import TCHAR, expect as expect_line, rattle_bytes  # noqa: E402

MAX_FIELDS = 100
MAX_BLOCK = 16384


def is_vchar(c):
    return 33 <= c <= 126 or c >= 128


def field(buf):
    """("complete", e) / ("partial",) / ("invalid",), as specs.parse_field."""
    i = 0
    while i < len(buf) and buf[i] in TCHAR:
        i += 1
    if i == len(buf):
        return ("partial",)
    if buf[i] != 58 or i == 0:
        return ("invalid",)
    i += 1
    while i < len(buf) and buf[i] in (32, 9):
        i += 1
    while i < len(buf):
        c = buf[i]
        if c == 13:
            if i + 1 == len(buf):
                return ("partial",)
            return ("complete", i + 2) if buf[i + 1] == 10 else ("invalid",)
        if not (is_vchar(c) or c in (32, 9)):
            return ("invalid",)
        i += 1
    return ("partial",)


def block_unlimited(buf):
    pos, n = 0, 0
    while True:
        rest = buf[pos:]
        if rest[:2] == b"\r\n":
            return ("complete", n, pos + 2)
        if rest in (b"", b"\r"):
            return ("partial",)
        if n == MAX_FIELDS:
            return ("TooMany",)
        f = field(rest)
        if f[0] != "complete":
            return ("BadField",) if f[0] == "invalid" else ("partial",)
        pos += f[1]
        n += 1


def block(buf):
    r = block_unlimited(buf[:MAX_BLOCK])
    if r[0] == "partial" and len(buf) >= MAX_BLOCK:
        return ("TooLong",)
    return r


def expect(buf):
    line = expect_line(buf)
    if line[0] != "complete":
        return ("partial",) if line[0] == "partial" else ("BadLine",)
    _, m, t, v = line
    b = block(buf[m + t + 12:])
    if b[0] == "complete":
        return ("complete", m, t, b[1], m + t + 12 + b[2])
    return ("partial",) if b[0] == "partial" else ("BadHeaders",)


LINES = [b"GET / HTTP/1.1\r\n", b"GET /index.html HTTP/1.1\r\n",
         b"POST /api/v1/users HTTP/1.1\r\n", b"PUT /files/report.pdf HTTP/1.1\r\n",
         b"DELETE /items/42 HTTP/1.1\r\n", b"HEAD /status HTTP/1.0\r\n",
         b"OPTIONS * HTTP/1.1\r\n", b"GET /search?q=proof&lang=en HTTP/1.1\r\n",
         b"CONNECT example.com:443 HTTP/1.1\r\n", b"PATCH /users/7 HTTP/1.1\r\n"]

HEADER_SETS = [
    [],
    [b"Host: example.com"],
    [b"Host: example.com", b"User-Agent: curl/8.5.0", b"Accept: */*"],
    [b"Host: www.example.org",
     b"User-Agent: Mozilla/5.0 (X11; Linux x86_64; rv:128.0) Gecko/20100101 Firefox/128.0",
     b"Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
     b"Accept-Language: en-US,en;q=0.5", b"Accept-Encoding: gzip, deflate, br",
     b"Connection: keep-alive", b"Upgrade-Insecure-Requests: 1",
     b"Sec-Fetch-Dest: document", b"Sec-Fetch-Mode: navigate", b"Sec-Fetch-Site: none"],
    [b"Host: api.example.com", b"Content-Type: application/json", b"Content-Length: 27",
     b"Authorization: Bearer abc.def.ghi"],
    [b"Host: a", b"X-Empty:", b"X-Spaces:    ", b"X-Tab:\tvalue\t", b"X-Inner: a  b\tc"],
    [b"Host: a", b"X-Utf8: caf\xc3\xa9", b"X-High: \x80\xff"],
    [b"Host: a", b"Cookie: session=1234; theme=dark; lang=fr", b"Cache-Control: no-cache"],
    [b"X-" + bytes([65 + i % 26]) + b": " + str(i).encode() for i in range(100)],
    [b"Host: a", b"X-Long: " + b"v" * 4000],
]


def valid_cases():
    cases = []
    for i, line in enumerate(LINES):
        for j, headers in enumerate(HEADER_SETS):
            if (i + j) % 2 == 0 or j in (0, 3):
                cases.append(line + b"".join(h + b"\r\n" for h in headers) + b"\r\n")
    cases.append(b"POST /x HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello")
    cases.append(b"GET / HTTP/1.1\r\nHost: a\r\n\r\nGET / HTTP/1.1\r\n\r\n")
    return cases


def invalid_cases():
    base = b"GET / HTTP/1.1\r\n"
    bad_blocks = [
        b"Host : a\r\n\r\n", b" Host: a\r\n\r\n", b"\tHost: a\r\n\r\n", b": a\r\n\r\n",
        b"Ho st: a\r\n\r\n", b"Host\r\n\r\n", b"Host: a\r\n b\r\n\r\n",
        b"Host: a\r\n\tb\r\n\r\n", b"Host: a\n\r\n", b"Host: a\r\n\n",
        b"Host: a\rb\r\n\r\n", b"Host: a\x00\r\n\r\n", b"Host: a\x7f\r\n\r\n",
        b"Host: \x01\r\n\r\n", b"\r\r\n", b"\n", b"H\xc3\xa9: a\r\n\r\n",
        b"Host: a\r\nX(: b\r\n\r\n", b"Host: a\r\n\r\r\n",
        b"".join(b"A: " + str(i).encode() + b"\r\n" for i in range(101)) + b"\r\n",
        b"Host: a\r\nX-Big: " + b"v" * 16380 + b"\r\n\r\n",
    ]
    cases = [base + b for b in bad_blocks]
    for c in [0, 1, 8, 10, 11, 12, 14, 27, 31, 127]:
        cases.append(base + b"X-Bad: a" + bytes([c]) + b"b\r\n\r\n")
    for c in [0, 9, 32, 34, 40, 41, 44, 47, 58, 59, 60, 61, 62, 63, 64, 91, 92, 93, 123, 125,
              127, 128, 255]:
        if c == 58:
            continue
        cases.append(base + b"X" + bytes([c]) + b"Y: a\r\n\r\n")
    cases += [b"GET / HTTP/2.0\r\nHost: a\r\n\r\n", b"GET  / HTTP/1.1\r\n\r\n",
              b"GET / HTTP/1.1\n\r\n", b"get / http/1.1\r\n\r\n", b"\r\nGET / HTTP/1.1\r\n\r\n"]
    return cases


def check_head(buf, e):
    if e[0] == "complete":
        return "check(complete_head(%s, %d, %d, %d, %d));" % (rattle_bytes(buf), e[1], e[2], e[3], e[4])
    if e[0] == "BadLine":
        return "check(bad_line(%s));" % rattle_bytes(buf)
    return "check(bad_headers(%s));" % rattle_bytes(buf)


def main():
    valid, invalid = valid_cases(), invalid_cases()
    root = os.path.join("corpus", "heads")
    rows = []
    for folder, cases in (("valid", valid), ("invalid", invalid)):
        os.makedirs(os.path.join(root, folder), exist_ok=True)
        for old in os.listdir(os.path.join(root, folder)):
            if old.endswith(".bin"):
                os.remove(os.path.join(root, folder, old))
        for i, buf in enumerate(cases):
            name = "%s/%03d.bin" % (folder, i)
            with open(os.path.join(root, name), "wb") as f:
                f.write(buf)
            e = expect(buf)
            assert (e[0] == "complete") == (folder == "valid"), (buf[:80], e)
            rows.append((name, " ".join(str(x) for x in e)))
    with open(os.path.join(root, "expected.tsv"), "w", newline="\n") as f:
        f.write("# file\texpected answer of parse_head\n")
        for name, e in rows:
            f.write("%s\t%s\n" % (name, e))

    lines = [
        "// Generated by scripts/gen_heads.py from the same cases as corpus/heads/.",
        "// Do not edit by hand.",
        "",
        "use super::*;",
        "",
        "fn check(condition: bool) {",
        "    if !condition {",
        "        abort();",
        "    }",
        "}",
        "",
        "fn complete_head(buf: &[u8], m: usize, t: usize, n: usize, e: usize) -> bool {",
        "    match parse_head(buf) {",
        "        Head::Complete(m2, t2, _, n2, e2) => m2 == m && t2 == t && n2 == n && e2 == e,",
        "        _ => false,",
        "    }",
        "}",
        "",
        "fn bad_line(buf: &[u8]) -> bool {",
        "    matches!(parse_head(buf), Head::Invalid(HeadError::BadLine(_)))",
        "}",
        "",
        "fn bad_headers(buf: &[u8]) -> bool {",
        "    matches!(parse_head(buf), Head::Invalid(HeadError::BadHeaders(_)))",
        "}",
        "",
        "/// Every strict prefix of a head that ends at `end` is Partial.",
        "fn prefixes_partial(buf: &[u8], end: usize) -> bool {",
        "    let mut k = 0;",
        "    while k < end && k < buf.len() {",
        "        if !matches!(parse_head(&buf[..k]), Head::Partial) {",
        "            return false;",
        "        }",
        "        k += 1;",
        "    }",
        "    true",
        "}",
    ]
    group = 8
    prefixes = 0
    for kind, cases in (("valid", valid), ("invalid", invalid)):
        for g in range(0, len(cases), group):
            lines += ["", "#[test]", "fn %s_%03d() {" % (kind, g)]
            for buf in cases[g:g + group]:
                e = expect(buf)
                lines.append("    " + check_head(buf, e))
                if e[0] == "complete":
                    lines.append("    check(prefixes_partial(%s, %d));" % (rattle_bytes(buf), e[4]))
                    prefixes += e[4]
            lines.append("}")
    with open(os.path.join("crates", "request", "src", "corpus.rt"), "w", newline="\n") as f:
        f.write("\n".join(lines) + "\n")
    print("%d valid, %d invalid, %d prefixes" % (len(valid), len(invalid), prefixes))


if __name__ == "__main__":
    main()
