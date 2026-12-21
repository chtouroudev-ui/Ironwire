# Specification: the request body

This document explains in plain English what `crates/body/specs/Lib.antt`
says. The AnTT file is the reference; this text is a reading aid. Source:
[RFC 9112, section 6](https://www.rfc-editor.org/rfc/rfc9112#section-6) and
[RFC 9110, section 8.6](https://www.rfc-editor.org/rfc/rfc9110#section-8.6).

Phase 3 is about knowing exactly where a request body ends. When a server
and a proxy in front of it disagree on that, an attacker can hide a second
request inside the body of the first: this is *request smuggling*. The goal
of this phase is that every request is either framed in exactly one way, or
rejected.

## Content-Length values (done)

    Content-Length = 1*DIGIT

`parse_length` reads a value as `parse_field` returns it (without the
spaces around it) and answers `Valid(n)` or `Invalid`. It is proven total,
equal to `specs.parse_length`, and to return at most `10^18 - 1`. Because of
that bound, the code can never overflow; the proof checks it at each digit.

### Choices

- **Digits only.** No sign, no spaces inside, no hexadecimal, no decimal
  point.
- **No lists.** RFC 9110 allows a recipient to accept `5, 5` (the same
  length repeated); this parser rejects it. A list is a sign of two
  `Content-Length` fields merged by a proxy, which is a known smuggling
  path.
- **At most 10^18 - 1** (just under 1 exabyte). Larger values are
  `Invalid`. A server will have a much smaller body limit of its own.
- **Leading zeros are allowed** (`007` is 7), as `1*DIGIT` allows.

### Examples (from `src/tests.rt`)

| Value | Result |
|---|---|
| `42` | 42 |
| `007` | 7 |
| `999999999999999999` | 10^18 - 1 |
| `1000000000000000000` | `Invalid` (too large) |
| (empty) | `Invalid` |
| `-1`, `+1`, `1.0`, `0x10`, `1 2` | `Invalid` |
| `5, 5` | `Invalid` |

## Still to come

- The framing of a request from its header block: `Content-Length`,
  `Transfer-Encoding: chunked`, or no body; every other combination
  rejected.
- A chunked body decoder.
