# Specification: the integers, strings and field lines of HPACK

This document explains in plain English what `crates/hpack/specs/Lib.antt`
says. The AnTT file is the reference; this text is a reading aid. Source:
RFC 7541, [section 5](https://www.rfc-editor.org/rfc/rfc7541#section-5) and
[section 6](https://www.rfc-editor.org/rfc/rfc7541#section-6).

HPACK compresses the fields of HTTP/2. This is its lowest layer, and **no
server uses it yet**: `ironwire-web` decodes HPACK with the crate `h2`. The
[Huffman code](spec-huffman.md) has its own crate; the tables and the fields themselves
come later
([ROADMAP.md](../ROADMAP.md#http2-proven-step-by-step)).

## An integer (`parse_int`, section 5.1)

An integer starts in the last N bits of a byte, its prefix. If the prefix is
not all ones, it is the value. Otherwise the value goes on in the bytes that
follow, seven bits in each, the least significant first, and the first bit of
each says whether another one follows.

`parse_int(mask, buf)` takes `mask = 2^N - 1`, the largest value of the
prefix, and leaves out the bits above it. It answers:

- `Complete(n, e)`: the value `n`, in the first `e` bytes. It is proven that
  `1 ≤ e ≤ length buf`.
- `Partial`: more bytes are needed.
- `Invalid`: a fifth byte after the prefix would be needed.

### Choices

- **At most four bytes after the prefix**, so a value is below 2^28 + 256 and
  nothing can overflow. The RFC asks for a limit, and leaves it open. A number
  this large is no index of a table and no length that a server should accept.
- **Zeros at the end are accepted** (`7f 80 00` is 127), as the RFC allows,
  within the four bytes.
- **`mask` is not checked to be `2^N - 1`.** Another one gives the answer of the
  spec, which then means nothing.

`proofs/Roundtrip.antt` proves `int-reads`: what the encoder of section 5.1,
written in the spec as `encode_int`, makes of a number below `mask + 2^28` is
read back as that number, whatever bytes follow. There is no encoder in the code
yet.

## A string (`parse_str`, section 5.2)

One bit H, a length with a prefix of seven bits, and that many octets.
`parse_str(max, buf)` answers `Complete(h, s, n)`: the octets are
`buf[s..s + n]`, and they are Huffman coded if `h`. It is proven that
`s + n ≤ length buf` and `n ≤ max`.

A length over `max` is `Invalid` before any octet has arrived. `max` counts the
octets as they are sent; a Huffman string can be up to 1.6 times as long once it
is decoded, which `crates/huffman` bounds by the room it is given.

## The start of a field line (`parse_line`, section 6)

The first bits of a line say what it is, and the rest of the byte is the prefix of
a number.

| First bits | Prefix | Answer |
|---|---|---|
| `1` | 7 bits | `Indexed(i, e)`: field `i` of the tables |
| `01` | 6 bits | `Literal(Add, i, e)`: a field to add to the dynamic table |
| `001` | 5 bits | `Resize(n, e)`: a new limit for the dynamic table |
| `0001` | 4 bits | `Literal(Never, i, e)`: a field never to be indexed, here or further on |
| `0000` | 4 bits | `Literal(Plain, i, e)`: a field that is not added |

`e` is how many bytes that takes, proven to be from 1 to `length buf`. In a literal, `i`
is the field whose name it has, or 0 if its name follows as a string at `e`; the string of
its value is next. `parse_str` reads those strings.

`Indexed` with field 0 is `Invalid`, as section 6.1 asks. Whether the tables have a field `i`,
and whether a new limit is one that they may have, is for the decoder to check.

`proofs/Roundtrip.antt` proves for each of the five that the bytes that an encoder writes,
as the spec has them (`tagged` and `encode_int`), are read back as that line, for every number
below the largest value of the prefix plus 2^28.

An answer of any of these functions other than `Partial` is proven to stay the same
whatever bytes come after (`specs/Stable.antt`).

## Examples (from `src/tests.rt`)

| Prefix | Bytes | Result |
|---|---|---|
| 5 bits | `0a` | 10 (RFC 7541, C.1.1) |
| 5 bits | `1f 9a 0a` | 1337 (C.1.2) |
| 8 bits | `2a` | 42 (C.1.3) |
| 7 bits | `7f ff ff ff ff` | `Invalid` |
