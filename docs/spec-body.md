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

## Framing from the header block (done)

`framing(block, count)` takes a header block and its number of fields, as
`parse_block` returns them, and answers:

- `NoBody`: no `Content-Length` and no `Transfer-Encoding` field;
- `Sized(n)`: exactly one `Content-Length`, with a valid value `n`;
- `Chunked`: exactly one `Transfer-Encoding`, whose value is `chunked`;
- `Invalid`: anything else.

It is proven total and equal to `specs.framing`, which reads the fields one
after the other (`specs.frame`) and folds them with `specs.add_field`:
the first framing field decides, and any second one, of either kind, makes
the request invalid.

### Choices, and why they block smuggling

RFC 9112, section 6.3 lists what a server must do; this parser takes the
strict side of every choice it leaves open.

- **Both `Content-Length` and `Transfer-Encoding`: rejected.** RFC 9112
  allows a server to ignore `Content-Length` in that case, but says it
  ought to be handled as an error, since it is how CL.TE and TE.CL
  smuggling work.
- **Two `Content-Length` fields: rejected**, even with the same value, and
  so is a list (`5, 5`).
- **Two `Transfer-Encoding` fields: rejected**, and so is any value other
  than exactly `chunked`: `gzip, chunked`, `chunked, gzip`, `identity`,
  `chunked;` or an empty value. Other codings are not supported (a server
  answers 501), and a list is where most TE parsing differences hide.
- **Names and `chunked` are compared without case**, as RFC 9110 requires
  (`CONTENT-LENGTH`, `cHuNkEd`). Nothing else is folded: `Content_Length`
  or `Content-Length-X` are ordinary fields.
- **The count must match.** If `block` holds fewer complete fields than
  `count` says, the answer is `Invalid`; fields after `count` are not
  looked at. Use the count that `parse_block` gave for the same bytes.

Not yet covered: an HTTP/1.0 request with `Transfer-Encoding`, which RFC
9112 says to treat as faulty. That needs the version from the request line
and comes with the step that ties framing to `parse_head`.

### Examples (from `src/tests.rt`)

| Header block | Framing |
|---|---|
| `Host: a` | `NoBody` |
| `Content-Length: 42` | `Sized(42)` |
| `CONTENT-LENGTH:   7   ` | `Sized(7)` |
| `Transfer-Encoding: chunked` | `Chunked` |
| `transfer-encoding: CHUNKED` | `Chunked` |
| `Content-Length: 5` + `Transfer-Encoding: chunked` | `Invalid` |
| `Transfer-Encoding: chunked` + `Content-Length: 5` | `Invalid` |
| `Content-Length: 5` + `Content-Length: 5` | `Invalid` |
| `Transfer-Encoding: gzip, chunked` | `Invalid` |
| `Transfer-Encoding: chunked;` | `Invalid` |

## No ambiguous request is accepted (done)

`proofs/NoSmuggling.antt` proves two theorems about `specs.framing`, and
`framing` carries them as the clauses `only_one_length` and `only_chunked`.
With `count_named name count block` the number of fields among the first
`count` of the block whose name is `name` (without case):

    framing block count ≡ Sized n
      → count_named "content-length" count block ≡ 1
      × count_named "transfer-encoding" count block ≡ 0

    framing block count ≡ Chunked
      → count_named "transfer-encoding" count block ≡ 1
      × count_named "content-length" count block ≡ 0

So a body length is only ever taken from a request that has exactly one
framing field. Every request where two parts of a chain could disagree on
where the body ends (CL.TE, TE.CL, CL.CL, TE.TE) gets `Invalid`. Together
with the `chunked`-only rule and `parse_length`'s digits-only rule, this is
the gate of phase 3 for the framing; the chunked decoder is next.

The proof follows the fold: once a framing field was seen, the answer can
only stay the same or become `Invalid` (`frame-stuck`), and the two field
names cannot both match one name, as their lengths differ (`not_both`).

## Still to come

- The framing of a whole request, with its version.
- A chunked body decoder.
