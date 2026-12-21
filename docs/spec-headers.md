# Specification: HTTP/1.1 header fields

This document explains in plain English what `crates/headers/specs/Lib.antt`
says. The AnTT file is the reference; this text is a reading aid. Sources:
[RFC 9112, section 5](https://www.rfc-editor.org/rfc/rfc9112#section-5) and
[RFC 9110, sections 5.5 and 5.6](https://www.rfc-editor.org/rfc/rfc9110#section-5.5).

Every function reads a buffer that may hold only the start of the input and
answers `Complete`, `Partial` (more bytes are needed) or `Invalid` (no more
bytes can help).

## One field line (done)

    field-line = field-name ":" OWS field-value OWS CRLF

`parse_field` returns `Complete(m, s, v, e)`: the name is `buf[..m]`, the
value is `buf[s..s + v]`, and the whole line, CRLF included, is `buf[..e]`.
It is proven total and equal to `specs.parse_field`, and proven to give
positions inside the buffer (`m < s`, `s + v + 2 ≤ e ≤ length buf`).

It is built from three proven pieces:

- `parse_name`: one or more `tchar`, then `:`.
- `ows_len`: the spaces and tabs after the `:`.
- `parse_value`: the value and its CRLF. The value ends at its last visible
  byte, so the spaces and tabs before the CRLF are not part of it.
- `vchar_run`: how many field-vchars start a buffer. `parse_value` first
  skips them, 16 bytes at a time (`Simd<u8, 16>`: a byte below 33 or equal
  to 127 stops the run), then reads the rest byte by byte. The proof
  (`proofs/Fast.antt`) shows that skipping the run leaves the spec exactly
  where reading those bytes one at a time would, so the answer is the same.

### Choices

- **No space before the colon.** RFC 9112, section 5.1 says a server must
  reject `Host : a`. It is `Invalid(BadName)`, like any byte that is not a
  `tchar` in the name.
- **Empty values are allowed** (`A:` then CRLF): `field-value` may be empty.
- **obs-text is allowed in values.** Bytes 0x80 to 0xFF are accepted, as RFC
  9110 allows, so that existing clients keep working. The value is returned
  as bytes; nothing is decoded.
- **Control characters are rejected in values**: NUL, DEL (0x7F), and every
  byte below 0x20 except tab. RFC 9110, section 5.5 says a recipient must
  reject or replace CR, LF and NUL; rejecting is the safer choice.
- **CR must be followed by LF.** A bare CR or a bare LF is
  `Invalid(BadValue)`. Accepting a bare LF as a line end is allowed by RFC
  9112 but is one source of request smuggling, so it is refused.
- **Spaces and tabs inside a value are kept** (`b c` stays `b c`).
- **Line folding** (obs-fold, a line that starts with a space) is not handled
  here. The next field line would start with a space, which is not a `tchar`,
  so it is `Invalid(BadName)`. RFC 9112, section 5.2 allows a server to reject
  it.

### Examples (from `src/tests.rt`)

| Input | Result |
|---|---|
| `Host: example.com\r\n` | name `Host`, value `example.com`, 19 bytes |
| `A: \t b \t \r\n` | value `b` |
| `A: b\tc  \r\n` | value `b\tc` |
| `A:\r\n` | empty value |
| `X: café\r\n` (UTF-8) | value `café` as 5 bytes |
| `Host: a\r` | `Partial` |
| `Host : a\r\n` | `Invalid(BadName)` |
| `: a\r\n` | `Invalid(BadName)` |
| `A: b\nc\r\n` | `Invalid(BadValue)` |
| `A: b\x00\r\n` | `Invalid(BadValue)` |

## The header block (done)

    header-block = *( field-line ) CRLF

`parse_block` returns `Complete(n, e)`: `n` field lines, then the empty line,
and the block is `buf[..e]`. To get the fields, call `parse_field` at the
start, then at the end of each line. It is proven total and equal to
`specs.parse_block`, with `n ≤ 100` and `e ≤ length buf`.

The spec reads at most `max_fields` lines with a counter that goes down
(`specs.block left n pos buf`), so it is plainly finite. The code does the
same with a `while left > 0` loop; `proofs/Block.antt` proves that one turn
of the loop is one step of the spec.

### Limits

- **At most 100 fields** (`MAX_FIELDS`). After 100 lines, anything but the
  empty line is `Invalid(TooMany)`. httparse has no fixed limit: the caller
  gives it an array, often of 64 or 100 headers.
- **At most 16 KiB** for the whole block, empty line included (`MAX_BLOCK`).
  As for the request line, only the first 16 KiB are read; if they do not
  finish the block and there are that many bytes, it is `Invalid(TooLong)`.
  The same caveat applies: a block a little under 16 KiB can be `Partial`
  even though it can only end as too long.

### Choices

- **The block may be empty**: a lone CRLF is a block of 0 fields.
- **The empty line must be CRLF.** A bare LF, or CR followed by another byte,
  is not an empty line; it is then read as a field line, and fails as
  `Invalid(BadField)`.
- **Line folding is rejected** (`Invalid(BadField)`): a line that starts with
  a space is not a field line.
- **Bytes after the block are not read.** `Complete(n, e)` only looks at
  `buf[..e]`; the body, if any, starts at `e`.

### Examples (from `src/tests.rt`)

| Input | Result |
|---|---|
| `\r\n` | 0 fields, 2 bytes |
| `Host: a\r\n\r\n` | 1 field, 11 bytes |
| `Host: a\r\nAccept: */*\r\n\r\nbody` | 2 fields, 24 bytes |
| `Host: a\r\n` | `Partial` |
| `Host: a\r\n b\r\n\r\n` (folding) | `Invalid(BadField)` |
| 100 fields, then CRLF | 100 fields |
| 101 fields | `Invalid(TooMany)` |
| one 16,382-byte field, then CRLF | 16,384 bytes, accepted |
| one 16,383-byte field, then CRLF | `Invalid(TooLong)` |

## Once decided, always decided (done)

`specs/Stable.antt` proves, for every buffer `buf` and every bytes `more`:

    parse_block buf ≠ Partial  →  parse_block (buf ++ more) ≡ parse_block buf

This is the `settled` clause of `parse_block`. So a server can parse the
bytes it has, and if the answer is `Complete` or `Invalid`, no later byte can
change it: no field line or block is rejected early and accepted later, or
the reverse. On the way, the same is proven for `parse_field`, and that a
complete field line and a complete block end inside the buffer.

## The whole request head (done: the gate of phase 2)

The crate `crates/request` puts the two parts together:

    request-head = request-line header-block

`parse_head` returns `Complete(m, t, v, n, e)`: the request line as
`parse_request_line` reads it (method `buf[..m]`, target
`buf[m + 1..m + 1 + t]`, version `v`), then a header block of `n` fields
that starts at `m + t + 12`, and the whole head is `buf[..e]`. The body, if
any, starts at `e`. Errors say which part is wrong: `BadLine(reason)` or
`BadHeaders(reason)`.

Proven, with no axiom:

- total, and equal to `specs.parse_head`, which is the request line's spec
  followed by the block's spec;
- `m + t + 12 ≤ e ≤ length buf`;
- a head that is complete or invalid stays so whatever bytes follow
  (`proofs/Stable.antt`, built from the same law for each part).

So a full GET request such as

    GET /index.html HTTP/1.1\r\nHost: example.com\r\nAccept: */*\r\n\r\n

is parsed by proven code end to end. The limits add up: at most 8 KiB for
the line and 16 KiB for the block.

The laws "decided stays decided" of `request_line` and `headers` now live in
their `specs/Stable.antt`, not in `proofs/`, because a crate can only use
the specs of the crates it depends on.

## Tests and benchmark (done)

`scripts/gen_heads.py` writes `corpus/heads/` (62 valid and 58 invalid
heads, with expected answers from an independent Python reading of these
specs) and `crates/request/src/corpus.rt`, which checks the proven parser on
every head and checks that every strict prefix of each valid head (31,941
prefixes) is `Partial`. The benchmark on these heads is in
`docs/benchmarks.md`.
