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

`specs.parse_version buf` reads `HTTP/1.`, one decimal digit and CRLF.

| `buf` | Result |
|---|---|
| starts with `HTTP/1.1\r\n` through `HTTP/1.9\r\n` | `Complete(Http11)` (10 bytes) |
| starts with `HTTP/1.0\r\n` | `Complete(Http10)` (10 bytes) |
| a strict prefix of any of these endings | `Partial` |
| anything else | `Invalid` |

`against` and `parse_version` in `src/lib.rt` are proven to return exactly
the spec's value, for every buffer, and to be total.

### Choices

- **HTTP/1.x only.** RFC 9112, section 2.3 gives each version number one
  digit. A higher minor version uses HTTP/1.1 rules (RFC 9110, section 6.2).
  `HTTP/1.10`, `HTTP/2.0` and `HTTP/0.9` are `Invalid`.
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
| `HTTP/1.2\r\n` | `Complete(Http11)` |
| `HTTP/1.9\r` | `Partial` |
| `HTTP/1.10\r\n` | `Invalid` |
| `http/1.1\r\n` | `Invalid` |
| `HTTP/1.1\n` | `Invalid` |
| `HTTP/1.1 \r\n` | `Invalid` |
| `HTTP/1.1\r\r` | `Invalid` |
| `HTTP/0.9\r\n` | `Invalid` |

## The whole line (done)

`specs.parse_unlimited buf` chains the three pieces. Each piece starts right
after the space that ends the one before:

1. `parse_method buf`. `Partial` gives `Partial`, `Invalid` gives
   `Invalid(BadMethod)`, `Complete(m)` goes on.
2. `parse_target (drop (m + 1) buf)`. Same, with `Invalid(BadTarget)`;
   `Complete(t)` goes on.
3. `parse_version` on what follows the target's space. `Complete(v)` gives
   `Complete(m, t, v)`; `Invalid` gives `Invalid(BadVersion)`.

So `Complete(m, t, v)` means: the method is `buf[..m]`, the target is
`buf[m + 1..m + 1 + t]`, the version is `v`, and the line, CRLF included,
is exactly the first `m + t + 12` bytes. Nothing is copied.

`specs.parse_request_line buf` adds the 8 KiB limit. It reads only the
first 8192 bytes (`take 8192 buf`). If they hold a complete line, or an
invalid one, that is the answer. If they are only the start of a line:
`Invalid(TooLong)` when `buf` already has 8192 bytes or more, `Partial`
otherwise.

`parse_unlimited` and `parse_request_line` in `src/lib.rt` are proven to
return exactly the spec's value, for every buffer, and to be total. They
also prove, as a separate clause, that a `Complete(m, t, v)` line fits in
the buffer: `m + t + 12 ≤ length buf`.

### Choices

- **8 KiB, CRLF included.** RFC 9112, section 3 only asks servers to support
  lines of at least 8000 octets. A line of exactly 8192 bytes is accepted;
  8193 bytes is `TooLong`, as soon as 8192 bytes have arrived without a
  complete line.
- **The first error wins.** A line with a bad method and a bad version is
  `BadMethod`. A line cut by the limit inside a bad target is `BadTarget`,
  since that is visible within the first 8192 bytes.
- **No CRLF where a space is expected.** `GET /\r\n` (no version, as in
  HTTP/0.9) is `BadTarget`: CR is not a target byte.

### Examples (from `src/tests.rt`)

| Input | Result |
|---|---|
| `GET / HTTP/1.1\r\n` | `Complete(3, 1, Http11)` |
| `POST /users?id=42 HTTP/1.0\r\n` | `Complete(4, 12, Http10)` |
| `OPTIONS * HTTP/1.1\r\nHost: a\r\n\r\n` | `Complete(7, 1, Http11)` |
| `CONNECT example.com:443 HTTP/1.1\r\n` | `Complete(7, 15, Http11)` |
| (empty), `GET`, `GET `, `GET /index.html`, `GET /index.html `, `GET /index.html HTTP/1.1`, `GET /index.html HTTP/1.1\r` | `Partial` |
| `GET\t/ HTTP/1.1\r\n`, ` GET / HTTP/1.1\r\n` | `Invalid(BadMethod)` |
| `GET  / HTTP/1.1\r\n`, `GET /a\0b HTTP/1.1\r\n`, `GET /\r\n` | `Invalid(BadTarget)` |
| `GET / HTTP/2.0\r\n`, `GET / HTTP/1.1\n` | `Invalid(BadVersion)` |
| a valid line of exactly 8192 bytes | `Complete(3, 8177, Http11)` |
| the same line with 8193 bytes, whole or cut at 8192 | `Invalid(TooLong)` |
| that 8193-byte line cut at 8191 bytes | `Partial` |

## Once decided, always decided (roadmap contract 3, done)

`specs/Stable.antt` proves, for every buffer `buf` and every `more`:

    ¬ (parse_request_line buf ≡ Partial)
      → parse_request_line (buf ++ more) ≡ parse_request_line buf

So an `Invalid` line stays invalid, with the same reason, whatever bytes
arrive next; a server can reject it at once, without waiting. The same holds
for a `Complete` line: bytes after the CRLF never change it. This is the
`settled` clause of `parse_request_line`.

The proof goes piece by piece: `until_space`, `against` and `parse_version`
each keep their answer when bytes are appended, and a `Complete` piece is
proven to end inside the buffer, so the next piece starts at the same place.
For the 8 KiB limit, it splits on whether `buf` already has 8192 bytes.

## A partial line can be finished (roadmap contract 4, done without the limit)

`proofs/Partial.antt` proves, for every buffer `buf`:

    parse_request_line buf ≡ Partial
      → there are bytes `more`, and m, t, v, such that
        parse_unlimited (buf ++ more) ≡ Complete(m, t, v)

The proof builds `more` itself: `A / HTTP/1.1\r\n` if the line stops in
the method and `/ HTTP/1.1\r\n` if it stops in the target. In the version,
it finishes `HTTP/1.1\r\n` if the minor digit is missing. Otherwise it
finishes just the CRLF. This is the `can_finish` clause of `parse_request_line`.

### What the 8 KiB limit changes

The roadmap asked for "a `Partial` buffer is a possible prefix of a valid
line". With the limit, that is **false** for this spec, and the proof shows
why it is stated without the limit: a buffer of 8191 bytes such as
`GET /aaa…a` is `Partial`, but at least 11 more bytes (` HTTP/1.1\r\n`) are
needed, so every way to finish it is longer than 8192 bytes and ends as
`TooLong`. The parser waits until 8192 bytes have arrived before saying so.
Since that wait is bounded by the limit itself, this is accepted for now. A
stricter parser would answer `TooLong` as soon as the shortest possible end
no longer fits.

## Path and query (done)

`specs.path_len target` is the number of bytes before the first `?`, or the
whole length if there is none. For a `Complete(m, t, v)` line, call
`path_len` on the target `buf[m + 1..m + 1 + t]`: the path is its first
`path_len` bytes, and if a `?` follows, the query is everything after it.

`path_len` in `src/lib.rt` is proven to return exactly `specs.path_len`,
and to be at most the target's length.

### Choices

- **The first `?` splits.** `/a?b?c` has path `/a` and query `b?c`, as in
  RFC 3986, section 3.4, where `?` may appear inside a query.
- **No decoding.** `%7E` stays as three bytes, and `+` is not a space.
- **The split is a separate step**, not part of `Line`, so a caller that
  does not need it pays nothing.

### Examples (from `src/tests.rt`)

| Target | `path_len` |
|---|---|
| `/users?id=42` | 6 |
| `/users` | 6 |
| `/?` | 1 (empty query) |
| `?a` | 0 (empty path) |
| `/a?b?c` | 2 |
| `*` | 1 |
| (empty) | 0 |

## Still to come

- Optionally, the stricter limit described in contract 4 above.
