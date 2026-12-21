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

## Still to come

- A route table: the first route whose method and pattern match.
- Validation of parameters (numbers, percent-decoding) and the query string.
