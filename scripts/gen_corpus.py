#!/usr/bin/env python3
"""Writes the request-line corpus and the Rattle tests generated from it.

Run from the repository root: python3 scripts/gen_corpus.py

- corpus/valid/NNN.bin and corpus/invalid/NNN.bin hold one input each, as
  raw bytes. corpus/expected.tsv gives the answer for each file.
- crates/request_line/src/corpus.rt holds one test per group of inputs.

The expected answers come from `expect` below, an independent Python
reading of docs/spec-request-line.md. The Rattle tests check that the proven
parser agrees with it on every input, and that every strict prefix of a
valid line is Partial.
"""

import os

MAX_LINE = 8192
TCHAR = set(b"!#$%&'*+-.^_`|~0123456789"
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz")
ENDINGS = {b"HTTP/1.%d\r\n" % n: "Http10" if n == 0 else "Http11" for n in range(10)}


def is_target_byte(c):
    return 33 <= c <= 126


def piece(buf, allowed):
    """("complete", n) / ("partial",) / ("invalid",), as specs.until_space."""
    for i, c in enumerate(buf):
        if allowed(c):
            continue
        if c == 32 and i > 0:
            return ("complete", i)
        return ("invalid",)
    return ("partial",)


def version(buf):
    for end, name in ENDINGS.items():
        if buf[:len(end)] == end:
            return ("complete", name)
    for end in ENDINGS:
        if end[:len(buf)] == buf:
            return ("partial",)
    return ("invalid",)


def unlimited(buf):
    p = piece(buf, lambda c: c in TCHAR)
    if p[0] != "complete":
        return ("BadMethod",) if p[0] == "invalid" else ("partial",)
    m = p[1]
    rest = buf[m + 1:]
    p = piece(rest, is_target_byte)
    if p[0] != "complete":
        return ("BadTarget",) if p[0] == "invalid" else ("partial",)
    t = p[1]
    v = version(rest[t + 1:])
    if v[0] == "complete":
        return ("complete", m, t, v[1])
    return ("BadVersion",) if v[0] == "invalid" else ("partial",)


def expect(buf):
    r = unlimited(buf[:MAX_LINE])
    if r[0] == "partial" and len(buf) >= MAX_LINE:
        return ("TooLong",)
    return r


METHODS = [b"GET", b"POST", b"PUT", b"DELETE", b"HEAD", b"OPTIONS", b"PATCH",
           b"CONNECT", b"TRACE", b"M-SEARCH", b"PROPFIND", b"get", b"X",
           b"!#$%&'*+-.^_`|~", b"A1B2"]
TARGETS = [b"/", b"/index.html", b"/users?id=42", b"/a/b/c/d/e/f",
           b"/search?q=rust&page=2", b"/%7Euser", b"/a{b}", b"*",
           b"http://example.com/a?b", b"example.com:443", b"/?", b"/a?b?c",
           b"/" + b"x" * 200]
VERSIONS = [b"HTTP/1.1\r\n", b"HTTP/1.0\r\n"]


def valid_cases():
    cases = []
    for i, m in enumerate(METHODS):
        for j, t in enumerate(TARGETS):
            if (i + j) % 2 == 0:
                cases.append(m + b" " + t + b" " + VERSIONS[(i + j) // 2 % 2])
    # Bytes after the line (headers) do not change the answer.
    cases.append(b"GET / HTTP/1.1\r\nHost: a\r\n\r\n")
    cases.append(b"POST /x HTTP/1.0\r\nContent-Length: 0\r\n\r\n")
    cases.append(b"GET / HTTP/1.1\r\n\x00\xff")
    cases.extend(b"GET / HTTP/1.%d\r\n" % n for n in range(2, 10))
    return cases


def invalid_cases():
    cases = [
        b" GET / HTTP/1.1\r\n", b"\r\nGET / HTTP/1.1\r\n", b"GET\t/ HTTP/1.1\r\n",
        b"GE(T / HTTP/1.1\r\n", b"GE)T / HTTP/1.1\r\n", b"G,ET / HTTP/1.1\r\n",
        b"GE/T / HTTP/1.1\r\n", b"GE:T / HTTP/1.1\r\n", b"GE;T / HTTP/1.1\r\n",
        b"GE<T / HTTP/1.1\r\n", b"GE=T / HTTP/1.1\r\n", b"GE>T / HTTP/1.1\r\n",
        b"GE?T / HTTP/1.1\r\n", b"GE@T / HTTP/1.1\r\n", b"GE[T / HTTP/1.1\r\n",
        b"GE\\T / HTTP/1.1\r\n", b"GE]T / HTTP/1.1\r\n", b"GE{T / HTTP/1.1\r\n",
        b"GE}T / HTTP/1.1\r\n", b"GE\"T / HTTP/1.1\r\n", b"G\x00ET / HTTP/1.1\r\n",
        b"G\x7fET / HTTP/1.1\r\n", b"G\xc3\xa9T / HTTP/1.1\r\n", b"GET\r\n",
        b"GET\n", b"\x00", b"\xff",
        b"GET  / HTTP/1.1\r\n", b"GET /a\tb HTTP/1.1\r\n", b"GET /a\x00 HTTP/1.1\r\n",
        b"GET /a\x7f HTTP/1.1\r\n", b"GET /caf\xc3\xa9 HTTP/1.1\r\n", b"GET /\r\n",
        b"GET /\n", b"GET /a\rb HTTP/1.1\r\n", b"GET /a\nb HTTP/1.1\r\n",
        b"GET / HTTP/2.0\r\n", b"GET / HTTP/1.10\r\n", b"GET / HTTP/0.9\r\n",
        b"GET / http/1.1\r\n", b"GET / HTTP/1.1\n", b"GET / HTTP/1.1 \r\n",
        b"GET / HTTP/1.1\r\r", b"GET / HTTP/11\r\n", b"GET / HTTP/1.x\r\n",
        b"GET / HTTP /1.1\r\n", b"GET /  HTTP/1.1\r\n", b"GET / HTTP/1.1\t\r\n",
        b"GET / XTTP/1.1\r\n", b"GET / HTTP\\1.1\r\n",
    ]
    for c in [0, 1, 9, 10, 13, 27, 31, 34, 40, 41, 44, 47, 58, 59, 60, 61, 62,
              63, 64, 91, 92, 93, 123, 125, 127, 128, 200, 255]:
        cases.append(b"GE" + bytes([c]) + b"T / HTTP/1.1\r\n")
    for c in [0, 1, 9, 10, 13, 31, 127, 128, 200, 255]:
        cases.append(b"GET /a" + bytes([c]) + b"b HTTP/1.1\r\n")
    for v in [b"HTTP/1.1", b"HTTP/1.0", b"HTTP/1.", b"HTTP/"]:
        for c in [0, 32, 65, 255]:
            cases.append(b"GET / " + v + bytes([c]) + b"\r\n")
    return cases


def rattle_bytes(buf):
    out = []
    for c in buf:
        if c == 92:
            out.append("\\\\")
        elif c == 34:
            out.append('\\"')
        elif 32 <= c <= 126:
            out.append(chr(c))
        else:
            out.append("\\x%02X" % c)
    return 'b"' + "".join(out) + '"'


def check_line(buf, e):
    if e[0] == "complete":
        return "check(complete_line(%s, %d, %d, %s));" % (
            rattle_bytes(buf), e[1], e[2], "true" if e[3] == "Http11" else "false")
    return "check(invalid_line(%s, Reason::%s));" % (rattle_bytes(buf), e[0])


def main():
    valid, invalid = valid_cases(), invalid_cases()
    rows = []
    for folder, cases in (("valid", valid), ("invalid", invalid)):
        os.makedirs(os.path.join("corpus", folder), exist_ok=True)
        for old in os.listdir(os.path.join("corpus", folder)):
            if old.endswith(".bin"):
                os.remove(os.path.join("corpus", folder, old))
        for i, buf in enumerate(cases):
            name = "%s/%03d.bin" % (folder, i)
            with open(os.path.join("corpus", name), "wb") as f:
                f.write(buf)
            e = expect(buf)
            assert (e[0] == "complete") == (folder == "valid"), (buf, e)
            rows.append((name, " ".join(str(x) for x in e)))
    with open(os.path.join("corpus", "expected.tsv"), "w", newline="\n") as f:
        f.write("# file\texpected answer of parse_request_line\n")
        for name, e in rows:
            f.write("%s\t%s\n" % (name, e))

    lines = [
        "// Generated by scripts/gen_corpus.py from the same cases as corpus/.",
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
        "fn complete_line(buf: &[u8], m: usize, t: usize, http11: bool) -> bool {",
        "    match parse_request_line(buf) {",
        "        Line::Complete(m2, t2, Version::Http11) => m2 == m && t2 == t && http11,",
        "        Line::Complete(m2, t2, Version::Http10) => m2 == m && t2 == t && !http11,",
        "        _ => false,",
        "    }",
        "}",
        "",
        "fn invalid_line(buf: &[u8], reason: Reason) -> bool {",
        "    match (parse_request_line(buf), reason) {",
        "        (Line::Invalid(Reason::BadMethod), Reason::BadMethod) => true,",
        "        (Line::Invalid(Reason::BadTarget), Reason::BadTarget) => true,",
        "        (Line::Invalid(Reason::BadVersion), Reason::BadVersion) => true,",
        "        (Line::Invalid(Reason::TooLong), Reason::TooLong) => true,",
        "        _ => false,",
        "    }",
        "}",
        "",
        "/// Every strict prefix of a line that ends at `end` is Partial.",
        "fn prefixes_partial(buf: &[u8], end: usize) -> bool {",
        "    let mut k = 0;",
        "    while k < end && k < buf.len() {",
        "        if !matches!(parse_request_line(&buf[..k]), Line::Partial) {",
        "            return false;",
        "        }",
        "        k += 1;",
        "    }",
        "    true",
        "}",
    ]
    group = 10
    for kind, cases in (("valid", valid), ("invalid", invalid)):
        for g in range(0, len(cases), group):
            lines += ["", "#[test]", "fn %s_%03d() {" % (kind, g)]
            for buf in cases[g:g + group]:
                e = expect(buf)
                lines.append("    " + check_line(buf, e))
                if e[0] == "complete":
                    end = e[1] + e[2] + 12
                    lines.append("    check(prefixes_partial(%s, %d));" % (rattle_bytes(buf), end))
            lines.append("}")
    with open(os.path.join("crates", "request_line", "src", "corpus.rt"), "w", newline="\n") as f:
        f.write("\n".join(lines) + "\n")
    prefixes = sum(expect(b)[1] + expect(b)[2] + 12 for b in valid)
    print("%d valid, %d invalid, %d prefixes" % (len(valid), len(invalid), prefixes))


if __name__ == "__main__":
    main()
