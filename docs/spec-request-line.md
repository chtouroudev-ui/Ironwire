# Specification: HTTP request line

This document explains, in plain English, the AnTT specification in
`crates/request_line/specs/Lib.antt`, and records every choice made while
reading [RFC 9112, section 3](https://www.rfc-editor.org/rfc/rfc9112#section-3).
It grows with the parser: only the parts listed here exist so far.

## Grammar (RFC 9112, section 3)

    request-line = method SP request-target SP HTTP-version CRLF
    method       = token
    token        = 1*tchar
    tchar        = "!" / "#" / "$" / "%" / "&" / "'" / "*" / "+" / "-" / "." /
                   "^" / "_" / "`" / "|" / "~" / DIGIT / ALPHA

`token` and `tchar` come from
[RFC 9110, section 5.6.2](https://www.rfc-editor.org/rfc/rfc9110#section-5.6.2).

## Method (done)

`specs.is_tchar c` is true exactly for the 15 symbols above, the digits
`0`-`9` (48-57), and the letters `A`-`Z` (65-90) and `a`-`z` (97-122).

`specs.parse_method buf` reads `buf` from the start, one byte at a time
(`specs.until_space`, shared with the target):

| Next byte | Result |
|---|---|
| none left | `Partial`: every byte so far is a `tchar`, so more bytes are needed |
| a `tchar` | keep reading |
| a space (32), after at least one `tchar` | `Complete(n)`: the method is `buf[..n]`, and `buf[n]` is the space |
| anything else | `Invalid` |

`parse_method` in `src/lib.rt` is proven to return exactly
`specs.parse_method buf`, for every buffer, and to be total (it always
terminates and never panics).

### Choices

- **Case-sensitive, any token.** The method is not checked against a list
  (`GET`, `POST`, ...). RFC 9110, section 9.1 says the method token is
  case-sensitive and that the set of methods is extensible, so `M-SEARCH`
  and `get` are valid methods. Deciding which methods a server supports is
  the caller's job.
- **No leading empty lines.** RFC 9112, section 2.2 lets a server ignore
  at least one empty line (CRLF) before the request line. This parser does
  not: `\r\nGET ...` is `Invalid`. Skipping them is left to the caller.
- **No length limit yet.** The 8 KiB limit of the whole line will be added
  with the assembly of the full line. The same holds for the target.
- **Exactly one space.** `GET  /` (two spaces) is `Complete(3)` here; the
  second space will make the request target invalid, once the target is
  parsed. RFC 9112, section 3 allows a lenient parser to accept other
  whitespace, but this one does not.

### Examples (from `src/tests.rt`)

| Input | Result |
|---|---|
| `GET / HTTP/1.1\r\n` | `Complete(3)` |
| `POST /users HTTP/1.1\r\n` | `Complete(4)` |
| `DELETE /x HTTP/1.1\r\n` | `Complete(6)` |
| `OPTIONS * HTTP/1.1\r\n` | `Complete(7)` |
| `M-SEARCH * HTTP/1.1\r\n` | `Complete(8)` |
| ``!#$%&'*+-.^_`|~09azAZ /`` | `Complete(21)` |
| (empty) | `Partial` |
| `G` | `Partial` |
| `GET` | `Partial` |
| ` GET / HTTP/1.1\r\n` (leading space) | `Invalid` |
| `GET\t/ HTTP/1.1\r\n` (tab) | `Invalid` |
| `GE(T / HTTP/1.1\r\n` | `Invalid` |
| `G\0ET / HTTP/1.1\r\n` (null byte) | `Invalid` |
| `GET\r\n` | `Invalid` |
| `\r\nGET / HTTP/1.1\r\n` | `Invalid` |

## Request target (done)

`specs.parse_target buf` reads the target with the same rule as the method
(`until_space`), but accepts any visible ASCII character: bytes 33 (`!`) to
126 (`~`). `buf` starts at the first byte after the method's space.

| Next byte | Result |
|---|---|
| none left | `Partial` |
| 33-126 | keep reading |
| a space (32), after at least one target byte | `Complete(n)`: the target is `buf[..n]` |
| anything else | `Invalid` |

`parse_target` in `src/lib.rt` is proven to return exactly
`specs.parse_target buf`, for every buffer, and to be total.

### Choices

- **Characters only, not structure.** RFC 9112, section 3.2 defines four
  forms (origin, absolute, authority, asterisk), built from URI characters
  (RFC 3986), which are all visible ASCII. This parser checks only the
  character set: it does not check which form the target has, nor that
  `%` is followed by two hex digits. Those checks are left to the caller (a
  router, later in the roadmap). So `/a{b}` is accepted, although `{` is not
  a URI character.
- **No bytes above 127.** UTF-8 in a raw target (`/café`) is `Invalid`: the
  RFC requires it to be percent-encoded (`/caf%C3%A9`). Some servers accept
  it anyway; this one does not.
- **No control characters**, including tab (9) and DEL (127).
- **Path and query are not split yet.** `/users?id=42` is one target; the
  split at the first `?` will come with the assembly of the full line.

### Examples (from `src/tests.rt`)

| Input | Result |
|---|---|
| `/ HTTP/1.1\r\n` | `Complete(1)` |
| `/users?id=42 HTTP/1.1\r\n` | `Complete(12)` |
| `http://example.com/a HTTP/1.1\r\n` (absolute form) | `Complete(20)` |
| `example.com:443 HTTP/1.1\r\n` (authority form) | `Complete(15)` |
| `* HTTP/1.1\r\n` (asterisk form) | `Complete(1)` |
| `/%7Euser HTTP/1.1\r\n` | `Complete(8)` |
| (empty) | `Partial` |
| `/users` | `Partial` |
| ` / HTTP/1.1\r\n` (empty target, two spaces) | `Invalid` |
| `/a\tb HTTP/1.1\r\n` (tab) | `Invalid` |
| `/a\0 HTTP/1.1\r\n` (null byte) | `Invalid` |
| `/a\x7F HTTP/1.1\r\n` (DEL) | `Invalid` |
| `/café HTTP/1.1\r\n` (raw UTF-8) | `Invalid` |
| `/\r\n` (no version) | `Invalid` |

## Version and line ending (done)

`specs.against pat buf` compares the start of `buf` with the bytes `pat`:
`Matched` if `buf` starts with all of `pat`, `NeedMore` if `buf` is a strict
prefix of `pat`, `Mismatch` as soon as a byte differs.

`specs.parse_version buf` tries `HTTP/1.1\r\n`, then `HTTP/1.0\r\n`:

| `buf` | Result |
|---|---|
| starts with `HTTP/1.1\r\n` | `Complete(Http11)` (10 bytes) |
| starts with `HTTP/1.0\r\n` | `Complete(Http10)` (10 bytes) |
| a strict prefix of either | `Partial` |
| anything else | `Invalid` |

`against` and `parse_version` in `src/lib.rt` are proven to return exactly
the spec's value, for every buffer, and to be total.

### Choices

- **Only HTTP/1.0 and HTTP/1.1.** RFC 9112, section 2.3 allows any
  `HTTP/DIGIT.DIGIT`, but this parser is for HTTP/1.x only: `HTTP/2.0`,
  `HTTP/1.2` and `HTTP/0.9` are `Invalid`. A server may answer them with
  505 (HTTP Version Not Supported).
- **Case-sensitive.** RFC 9112, section 2.3 says `HTTP` is case-sensitive, so
  `http/1.1` is `Invalid`.
- **CRLF only.** RFC 9112, section 2.2 lets a recipient accept a lone LF as a
  line ending. This parser does not: `HTTP/1.1\n` is `Invalid`. A lone CR is
  invalid too, as the RFC requires.
- **Nothing between the version and CRLF**, not even a space.

### Examples (from `src/tests.rt`)

| Input | Result |
|---|---|
| `HTTP/1.1\r\n` | `Complete(Http11)` |
| `HTTP/1.0\r\n` | `Complete(Http10)` |
| `HTTP/1.1\r\nHost: a\r\n` | `Complete(Http11)` (headers are not read) |
| (empty) | `Partial` |
| `HTTP/1.` | `Partial` |
| `HTTP/1.0` | `Partial` |
| `HTTP/1.1\r` | `Partial` |
| `HTTP/2.0\r\n` | `Invalid` |
| `HTTP/1.2\r\n` | `Invalid` |
| `http/1.1\r\n` | `Invalid` |
| `HTTP/1.1\n` | `Invalid` |
| `HTTP/1.1 \r\n` | `Invalid` |
| `HTTP/1.1\r\r` | `Invalid` |
| `HTTP/0.9\r\n` | `Invalid` |

## Still to come

The 8 KiB limit, the split of the target into path and query, and the
assembly into `parse_request_line`, with the contracts listed in the
milestone 1 section of [ROADMAP.md](../ROADMAP.md).
