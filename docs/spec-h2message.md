# Specification: what an HTTP/2 request says twice

This document explains in plain English what `crates/h2message/specs/Lib.antt`
says. The AnTT file is the reference; this text is a reading aid. Source:
[RFC 9113](https://www.rfc-editor.org/rfc/rfc9113), sections 8.1.1 (malformed messages) and
8.3.1 (`:authority`).

An HTTP/2 request may give its host in `:authority` and again in `host`, and the length of its body in
`content-length` and again with its DATA frames. When the two differ, two programs can read the same request in
two ways, which is what request smuggling needs. This crate refuses such a request. It comes after
[`h2field`](spec-h2field.md), which checks each field by itself. **No server uses it yet**: in
`ironwire-web` the crate `h2` and the framework do their own checks.

## The fields (`start`, `field`)

`field` takes the fields that follow the pseudo-header fields, one after another, with the value of
`:authority`, empty if there is none. `None` means a malformed request.

| Field | Accepted |
|---|---|
| `host` | once, if it is the same as `:authority`, whatever the case of the letters, or if there is no `:authority` |
| `content-length` | once, if it is a number as `body::parse_length` reads it: only digits, and at most 10^18 - 1 |
| any other | always |

## The body (`receive`, `end`)

`left` is how much is still to come: any length without `content-length`, else just so many
bytes. `receive` takes a DATA frame, and says `None` if it has more than what is left. `end` says
whether END_STREAM may come now: only when nothing is left.

## The rules (`proofs/Rules.antt`)

They hold for every list of fields and of DATA frames, however long
(`specs/Whole.antt` says what such a list leads to).

- `host-agrees`: in an accepted request there is at most one `host`, and it is the authority if there is one.
- `length-known`: either there was no `content-length`, or there was just one, and `left` is its value.
- `body-fits`: the DATA frames never have more bytes than `content-length` said.
- `body-whole`: when the body may end, they have just as many.

## Choices

- **Stricter than the RFC on `host`.** `example.com` and `example.com:443` are refused as different, though
  they may be the same place. The RFC says that a server SHOULD refuse those that differ, after any
  normalization that it likes.
- **A second `host` or `content-length` is refused**, even with the same value.
- **The caller leaves padding out of `size`**, and does not use `receive` and `end` for CONNECT, whose DATA
  frames are no body.
- **Not here:** whether there is any host at all, and whether the server answers for it.
