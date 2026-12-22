# Routing: specification notes

`crates/router` picks a handler from the method and the path of a request.
Its spec is `crates/router/specs/Lib.antt`; this page says the same in
plain English, with the choices made.

## One route (done)

A route's pattern is a path whose segments may be parameters:
`/users/:id/posts`. `match_route(pattern, path)` compares them one
`/segment` at a time:

- both have to start each segment with `/`;
- a pattern segment that starts with `:` is a parameter, and matches any
  segment of the path that is not empty (the name after `:` is only for
  people; the router never reads it);
- any other segment has to be equal, byte for byte;
- the match succeeds when the pattern and the path end together.

It returns `Match(n)`, with `n` the number of parameters, or `NoMatch`. It
is proven total and equal to the spec, and `n` is at most the length of the
pattern.

`param(pattern, path, k)` gives where parameter `k` (from 0) is in the
path: `At(s, v)`, the parameter is `path[s..s + v]`. It is proven total,
equal to the spec, with `1 ≤ v` and `s + v ≤ length path`. It does not look
at the segments after that parameter, so it is meant to be called once
`match_route` matched.

### Choices

- **The path is matched as it comes**, with no decoding: `%2F` is not a
  `/`, and `/users/%34%32` does not equal `/users/42`. A parameter is
  decoded on its own when read (step 3 of the plan), so an encoded `/`
  can never change which route matches.
- **Exact segments, case-sensitive**, as RFC 3986 says the path is.
- **No normalisation.** `/users/` and `/users` are different paths, `//`
  holds an empty segment that only an empty pattern segment matches, and
  `.` and `..` are plain segments. A server that wants them normalised (or
  rejected) does it before routing, on purpose.
- **A parameter is never empty**: `/users/:id` does not match `/users/`.
- **No wildcards** (`*rest`) for now.

### Examples (from `src/tests.rt`)

| Pattern | Path | Result |
|---|---|---|
| `/users/:id` | `/users/42` | `Match(1)`, parameter 0 at 7, 2 bytes |
| `/users/:id/posts/:post` | `/users/42/posts/107` | `Match(2)`, parameter 1 at 16, 3 bytes |
| `/` | `/` | `Match(0)` |
| `/users` | `/users/` | `NoMatch` |
| `/users` | `/Users` | `NoMatch` |
| `/users/:id` | `/users/` | `NoMatch` |
| `/users/:id` | `/users/42/posts` | `NoMatch` |

## A route table (done)

A table is text, one route per line: the method, one space, the pattern.

    GET /
    GET /users
    POST /users
    GET /users/:id
    DELETE /users/:id
    GET /users/:id/posts/:post

`dispatch(table, method, path)` reads the lines in order and returns:

- `Found(i, s, v)` for the first route whose pattern matches the path and
  whose method is the request's: route number `i` (from 0), with its
  pattern at `table[s..s + v]`, ready for `param`;
- `MethodNotAllowed` when no route matched with this method but at least
  one matched the path (a server answers 405);
- `NotFound` when no route matched the path (404).

It is proven total, equal to the spec (`specs.dispatch`), and in bounds
(`s + v ≤ length table`).

### Choices

- **Text, not a list of records.** A table written as text in the program
  (`b"GET /\nGET /users\n..."`) needs no allocation and no new type, and
  the proof reads it the way it reads a request. The route number says
  which handler to call.
- **First match wins.** Order the table from the most specific route to
  the least: put `GET /users/me` before `GET /users/:id`.
- **Methods are compared byte for byte**, as RFC 9110 says they are case
  sensitive: `get` is not `GET`.
- A line with no space, an empty line, and anything after a second space
  are not special: the first two are never a route, and the pattern is all
  that follows the first space.
- Lines end with LF; the last one may end the text without it.

## Checking parameters (done)

**Numbers.** `parse_number(buf)` reads an unsigned decimal number: one or
more digits and nothing else, at most `MAX_NUMBER` = 10^18 - 1. Leading
zeros are allowed (`007` is 7); a sign, spaces, `0x` or an exponent are
not. Proven total, equal to the spec, with no overflow.

**Percent-encoding.** `check_value(buf, slash)` checks that a value
percent-decodes well (RFC 3986, section 2.1) and gives its decoded length:

- `%` has to be followed by two hex digits, in either case;
- a decoded NUL byte (`%00`) is refused;
- a `/`, raw or as `%2F`, is refused unless `slash` is true.

A path parameter is checked with `slash` false: a parameter is one
segment, and `%2F` must never act as a second one once decoded (the root
of many path traversal bugs). A query value may allow it. `piece(buf)`
decodes the byte at the start of a buffer, for a caller that copies the
decoded value out. Both are proven total and equal to the spec; a piece
takes 1 to 3 bytes, inside the buffer, and the decoded length is at most
the encoded one.

| Value | `slash` | Result |
|---|---|---|
| `a%20b` | false | `Valid(3)` |
| `caf%C3%A9` | false | `Valid(5)` (UTF-8 is not checked) |
| `%2F` | false | `Invalid` |
| `%2F` | true | `Valid(1)` |
| `%00` | true | `Invalid` |
| `%4`, `%G1`, `%%41` | false | `Invalid` |

## The query string (done)

`query_value(query, key)` finds a value in the query string, the part of
the target after `?` (`request_line` gives where it is). The query is
`key=value` pairs separated by `&`; the first pair whose key is `key` wins,
and its value is `query[s..s + v]` (`At(s, v)`), else `Missing`. It is
proven total, equal to the spec, and in bounds.

- Keys are compared byte for byte, **still encoded**, and with case: a
  program asks for the keys it knows, which are plain ASCII.
- The value is returned **still encoded**; check it with
  `check_value(value, true)` before use. `+` is not turned into a space:
  that is HTML form encoding, not RFC 3986.
- A pair with no `=` (`flag`) has an empty value; a value may hold `=`
  (`a=1=2` gives `1=2`); empty pairs (`&&`) are skipped like any other.

| Query | Key | Value |
|---|---|---|
| `page=2&sort=name` | `sort` | `name` |
| `page=2&page=9` | `page` | `2` |
| `flag&x=1` | `flag` | empty |
| `a=1=2` | `a` | `1=2` |
| `page=2` | `Page` | `Missing` |

## Measured

`dispatch` is about 15 times slower than matchit, the router of axum, on a
table of 25 routes (0.35 µs against 0.024 µs per request): it reads the
table line by line. `dispatch_indexed`, which the server uses, is about 2.2
times slower (51 ns against 24 ns). See `docs/benchmarks.md`.

`match_route` compares a literal segment with `seg_eq`, in one pass that
stops at the first byte that differs, where the spec cuts both segments
with `seg_len` and then compares them with `same`. `proofs/Segment.antt`
proves the two say the same (`seg-same`, `seg-differ`, `walk-eq`), so the
contract of `match_route` did not change.

Note how methods are handled: `dispatch` reads on past a route whose
pattern matches but whose method does not, so `PUT /users/me` can reach
`PUT /users/:id` after `GET /users/me`. Routers that pick the pattern first
(matchit) answer 405 there. Put the routes in the order you mean.
