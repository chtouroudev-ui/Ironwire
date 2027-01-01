# Specification: the tables of HPACK

This document explains in plain English what `crates/hpacktable/specs/Lib.antt`
says. The AnTT file is the reference; this text is a reading aid. Source:
RFC 7541, [section 2.3](https://www.rfc-editor.org/rfc/rfc7541#section-2.3),
[section 4](https://www.rfc-editor.org/rfc/rfc7541#section-4) and
[appendix A](https://www.rfc-editor.org/rfc/rfc7541#appendix-A).

A field line of HPACK can name a field by its number. The numbers 1 to 61 are
the static table, the same for every connection; from 62 on they are the dynamic
table, which each side fills as fields arrive. **No server uses this crate yet**
([ROADMAP.md](../ROADMAP.md#http2-proven-step-by-step)).

## The static table

`fields` in the spec is the table of appendix A, a name and a value for each
field, with the letters in a comment above each. It is proven that, for `i` from 1
to 61,

- `static_name(i)` is the name of field `i`,
- `static_value(i)` is its value, empty where the RFC gives none.

Both give a part of one static text, so nothing is copied or allocated. The
caller has to show that `i` is from 1 to 61, or the build refuses the call.

An error in `fields` would not fail the build, so that is what to compare with the
RFC. It was made from two implementations that agree on it, the Python package
`hpack` 4.0.0 and the crate `h2` 0.4.21, and `src/tests.rt` has the whole table
again, in letters.

## The dynamic table

In the spec it is a list of fields, each a name and a value, the newest first. A field
counts for the length of its name, plus that of its value, plus 32 (`size`,
section 4.1).

`keep limit table` is what is left once the oldest fields are taken away until the
others count for `limit` at most (section 4.3): the newest ones that fit.
`proofs/Dynamic.antt` proves that it is what the RFC asks:

- `keep-fits`: it never counts for more than `limit`;
- `keep-longest`: it is the start of the table, and with one more field it would
  count for more than `limit`.

The program keeps the fields one after another in memory that the caller gives, each
as two lengths of two bytes, its name and its value (`stored`). That is 28 bytes
less than it counts for, so `limit` bytes are always enough. The caller keeps the
number of bytes in use. If those bytes are `stored_all table`, it is proven that

| Function | Leaves or gives |
|---|---|
| `add(store, used, limit, name, value)` | `stored_all (keep limit ((name, value) ∷ table))`, in at most `limit` bytes |
| `resize(bytes, limit)` | `stored_all (keep limit table)`, the first bytes of what was there |
| `lookup(bytes, index)` | `At(s, n, v)`: field `index`, 0 for the newest, has the `n` bytes at `s` as its name and the `v` bytes after them as its value. `Missing`: there is no such field |

A field that is too large for the table leaves it empty, and is no error (section 4.4).

If the bytes are no table, the functions still end, never panic and never leave the
memory they were given; what they answer then means nothing.

### Choices

- **A limit of at most 65,535**, so that a length fits in two bytes. HPACK starts with
  4,096, and a server chooses the most it allows.
- **Adding a field moves the others**, which costs up to `limit` bytes of copying for
  each field. A ring would not, but its fields could be cut in two. To be
  measured once something uses it.
- **The name and the value must not be in the table's own memory** when a field is
  added: the borrow checker refuses it. Section 4.4 warns of that mistake.
