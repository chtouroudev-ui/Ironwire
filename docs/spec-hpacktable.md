# Specification: the static table of HPACK

This document explains in plain English what `crates/hpacktable/specs/Lib.antt`
says. The AnTT file is the reference; this text is a reading aid. Source:
[RFC 7541, appendix A](https://www.rfc-editor.org/rfc/rfc7541#appendix-A).

A field line of HPACK can name a field by its number. The numbers 1 to 61 are
the static table, the same for every connection; from 62 on they are the dynamic
table, which this crate does not have yet
([ROADMAP.md](../ROADMAP.md#http2-proven-step-by-step)). **No server uses it yet.**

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
