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

`specs.parse_method buf` reads `buf` from the start, one byte at a time:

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
  with the assembly of the full line.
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

## Still to come

Request target, version, CRLF, the 8 KiB limit, and the assembly into
`parse_request_line`, with the contracts listed in the milestone 1 section
of [ROADMAP.md](../ROADMAP.md).
