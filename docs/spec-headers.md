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

## Still to come

- The header block: field lines until the empty line, with proven limits on
  the number of fields and on the total size.
- A full request: the request line, then the header block.
