# Specification: the Huffman code of HPACK

This document explains in plain English what `crates/huffman/specs/Lib.antt`
says. The AnTT file is the reference; this text is a reading aid. Source:
RFC 7541, [section 5.2](https://www.rfc-editor.org/rfc/rfc7541#section-5.2) and
[appendix B](https://www.rfc-editor.org/rfc/rfc7541#appendix-B).

The octets of an HPACK string may be Huffman coded: each octet becomes a code of
5 to 30 bits, the common ones the shortest. [`crates/hpack`](spec-hpack.md) finds
where such a string is, and this crate decodes it. **No server uses it yet**:
`ironwire-web` decodes HPACK with the crate `h2`.

## What a coded text is (`IsCode`)

`table` is the table of appendix B, a code and its length for each of the 256
octets. `IsCode src text` says that the bits of the bytes `src`, the most
significant of each first, are

1. the codes of the octets of `text`, one after another, then
2. a padding of at most seven bits, all ones.

Nothing else is a coded text. So these are refused, as section 5.2 asks: a padding
of eight bits or more, a padding with a zero, and the symbol EOS (thirty ones),
which has no octet.

## What is proven of `decode(src, out)`

- `Complete(n)`: `src` is the code of the first `n` bytes of `out`, and `n` is at
  most the length of `out`. `src` is the code of no other text.
- `TooLong`: any text of which `src` is the code is longer than `out`. There may
  be none: what comes after the point where `out` was full is not looked at.
- `Invalid`: `src` is the code of no text.
- It ends, never panics, and allocates nothing.

So `out` bounds what is decoded, whatever the string says. What `out` holds after
the first `n` bytes, or after another answer than `Complete`, is not specified.

## The tree

The program goes down a tree, one step for each bit. The tree is no part of the
specification: `proofs/Code.antt` proves that it reads a string of bits as a text
exactly when they are the codes of that text and a good padding. An error in the
tree would therefore fail the build. An error in `table` would not, so that is
what to compare with the RFC. It was made from two implementations that agree on
it, the Python package `hpack` 4.0.0 and the crate `h2` 0.4.21, and the tests decode
the strings of appendix C.4.

## Examples (from `src/tests.rt`)

| Bytes | Result |
|---|---|
| `a8 eb 10 64 9c bf` | `no-cache` (RFC 7541, C.4.2) |
| `1f` | `a`, then three ones |
| `18` | `Invalid`: the padding is `000` |
| `1f ff` | `Invalid`: eleven ones of padding |
| `ff ff ff ff` | `Invalid`: EOS |
