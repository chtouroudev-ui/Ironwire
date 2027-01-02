# Specification: a whole block of HPACK fields

This document explains in plain English what `crates/hpackblock/specs/Lib.antt`
says. The AnTT file is the reference; this text is a reading aid. Source:
RFC 7541, [section 3](https://www.rfc-editor.org/rfc/rfc7541#section-3),
[section 4.2](https://www.rfc-editor.org/rfc/rfc7541#section-4.2) and
[section 6](https://www.rfc-editor.org/rfc/rfc7541#section-6).

A block is all the compressed fields of a request, one line after another. This crate
puts together those before it: the numbers and strings of
[`hpack`](spec-hpack.md), the code of [`huffman`](spec-huffman.md) and the tables of
[`hpacktable`](spec-hpacktable.md), whose specs it uses as they are. **No server uses
it yet** ([ROADMAP.md](../ROADMAP.md#http2-proven-step-by-step)).

## What a line means

Between two lines a decoder knows three things (`State`): whether no field came yet,
the limit of the dynamic table, and the table. `LineAt` says what one line gives
and what it leaves:

| Line | Gives | The table after it |
|---|---|---|
| Indexed, number `i` (6.1) | field `i` of the two tables (`field_at`) | the same |
| Literal to add (6.2.1) | its name, a string or that of field `i`, and its value, a string | with the field added, `keep limit (f ∷ table)` |
| Literal not added, or never (6.2.2, 6.2.3) | the same | the same |
| New limit `l` (6.3) | nothing | `keep l table` |

Field `i` is in the static table up to 61, and field `i - 62` of the dynamic one after
that. A new limit is only allowed in front of all fields (section 4.2), and up to the
`max` that the caller gives. There is no meaning for a field that no table has,
a string that is cut, or a Huffman code that is not one.

`IsBlock` says that the whole block is such lines, from its first byte to its last.

## What is proven

`decode_block(block, store, used, limit, max, out)` has the dynamic table in the first
`used` bytes of `store`, and writes the fields into `out`, each as `hpacktable`
stores one, so `hpacktable::lookup` finds them there. If it answers
`Complete(n, u, l)`, then

- the block means the fields in the first `n` bytes of `out`, in their order;
- the first `u` bytes of `store` are the dynamic table that the block leaves, with the
  limit `l`, ready for the next block;
- `n` is at most the length of `out`.

And a refusal is right (`BlockRight`):

- `Invalid`: the block has no meaning at all.
- `TooLong`: in any meaning that the block has, the fields take more bytes than `out`
  has. It may have none: what comes after the field that did not fit is not looked at.
- After `Complete`, any meaning that the block has gives fields that are stored as those same `n`
  bytes, a table that is stored as those same `u` bytes, and the limit `l`.

The functions for the parts of a block, `text`, `known`, `indexed`, `literal` and `line`, say the
same of a part (`TextRight`, `KnownRight`, `StoredRight` and `StepRight`).

So the length of `out` bounds what a block decodes to, whatever it says. A few
bytes can name a large field many times, which is how a small block becomes a huge one;
here that ends with `TooLong`.

For any input at all, the function ends, never panics and never leaves the memory it
was given.

## What is not proven

- **That the spec gives a meaning to enough.** A refusal is right by `specs/Lib.antt`, which
  reads numbers as [`hpack`](spec-hpack.md) does, with at most four bytes after the prefix.
- **That a new limit comes when it must.** After a server lowers its `max`, section 4.2
  asks the client for a new limit in its next block. A block without one is
  accepted here, with the limit that the caller gives.

## Choices

- **`out` and `store` of at most 65,535 bytes**, so that a length fits in two bytes.
- **A field takes its name, its value and 4 bytes in `out`.** The size that HTTP/2 speaks
  of (`SETTINGS_MAX_HEADER_LIST_SIZE`) counts 32 bytes instead of 4.
- **After `TooLong` or `Invalid` the table is of no more use**, since some lines may have
  changed it, so the connection has to end. For `Invalid`, RFC 9113, section 4.3, asks
  for that anyway.
- **Never indexed fields are not marked in the output**, which matters only to a
  proxy that sends them on.
