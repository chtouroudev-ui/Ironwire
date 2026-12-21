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

## Still to come

- Validation of parameters (numbers, percent-decoding) and the query string.
