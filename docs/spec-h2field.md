# Specification: the fields of an HTTP/2 request

This document explains in plain English what `crates/h2field/specs/Lib.antt`
says. The AnTT file is the reference; this text is a reading aid. Source:
[RFC 9113](https://www.rfc-editor.org/rfc/rfc9113), sections 8.1 to 8.3 and 8.5 (CONNECT).

HPACK can carry any bytes as a name or a value. This crate takes the fields that
[`hpackblock`](spec-hpackblock.md) decodes, one after another, and says whether they make a request. If
not, it is malformed, which is a stream error. **No server uses it yet**: in `ironwire-web` the
crate `h2` does this.

## What a name stands for (`kind`)

| Name | Kind | Its value must be |
|---|---|---|
| `:method` | `Method` | a token, such as `GET` |
| `:scheme` | `Scheme` | a token |
| `:path` | `Path` | `*`, or `/` and then visible ASCII characters |
| `:authority` | `Authority` | one or more visible ASCII characters, without `@` |
| any other that starts with `:` | `Unknown` | refused |
| `te` | `Te` | `trailers` |
| `connection`, `proxy-connection`, `keep-alive`, `transfer-encoding`, `upgrade` | `Banned` | refused |
| any other | `Regular` | see below |

A regular field must be one that `response::field_ok` accepts, and its name must have no upper-case
letter. So its name is a token, and its value has no CR, LF, NUL or other control character, and no
space or tab at either end. The crate `response` has a proof that such a field, written in HTTP/1.1,
is read back as the same name and value.

## A request (`start`, `field`, `finish`)

`field` takes the next field, or says `None` for a malformed request. Pseudo-header fields come
first, and each at most once. After the last field, `finish` says whether the request is whole:
`:method`, `:scheme` and `:path`; or, for `CONNECT`, `:method` and `:authority`, without the other two.

`trailer` says whether a field may come after the body: only a regular one.

## The rules (`proofs/Rules.antt`)

The first three hold for every list of fields, however long, that is accepted as a whole
(`is_request` in `specs/Whole.antt`).

- `all-fine`: every field is what the table asks for. None is banned or unknown.
- `pseudo-once`: there is one method and at most one authority; and one scheme and one path, or for
  `CONNECT` neither of them and an authority.
- `pseudo-first`: no pseudo-header field comes after another field.
- `same-is`: the comparison with a known name says yes only for the same bytes.

## Choices

- **Stricter than the least that the RFC asks for.** Names are tokens, and paths and authorities
  have only visible ASCII characters, as in the HTTP/1.1 request line of this repository.
- **`te` must be exactly `trailers`**, in lower case, and it may not be in trailers.
- **Not here:** `cookie` fields that have to be joined, and the meaning of any value. Whether `host` says the
  same as `:authority`, and `content-length` the same as the DATA frames, is in
  [`h2message`](spec-h2message.md).
