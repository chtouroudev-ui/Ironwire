# server

The experimental HTTP/1.1 server of phase 5. **This directory is not
proven.** It is the I/O layer: it accepts connections, reads bytes, hands
them to the proven crates, and writes answers. Everything it does *to the
bytes of a request* is proven code; everything it does *with the socket*
is not.

| Step | Code | Proven? |
|---|---|---|
| Accept, read, write, time limits, threads | `server/src/main.rt` | no |
| Is the request complete, partial or invalid? Where does it end? | `request::parse_request` | yes |
| Method, target, path | `request::parse_head`, `request_line::path_len` | yes |
| Which route? 404 or 405? | `router::dispatch_indexed`, with the index `router::compile` builds once per connection or worker | yes |
| Path parameter, number | `router::param`, `router::parse_number` | yes |
| Query value, percent-encoding | `router::query_value`, `router::check_value` | yes |
| Chunked data, extensions skipped | `body::chunk_size` | yes: no bare CR or LF in an extension, at most 4 KiB per size line |
| Keep the connection open? (`Connection: close`, `keep-alive`, HTTP/1.0) | `connection::persistent` | yes |
| What to do next: answer, read, 400, 413, stop writing, close | `lifecycle::action`, `next`, `served`, the same machine in both modes | yes: an answer only for a complete request while open, nothing after the last answer, at most 1,000 requests per connection |
| Status line, header fields, `Content-Length`, numbers in bodies | `response::push_status`, `push_field`, `push_content_length`, `push_decimal` | yes: no CR or LF can get into a field, and lengths read back as written |
| Settings file | `config::check`, `config::get` | yes: the format; turning values into an address or a number is not |
| Access log fields | `accesslog::push_escaped` | yes: no LF, CR or quote can get into a line |
| May this path name a static file? | `paths::safe` | yes: no `.` or `..` segment, no hidden file |
| `Host` count, absolute-form targets, `HEAD`, an empty line before a request, 501 and 505, CORS, `/metrics`, `/ready` | `server/src/main.rt` | no |
| The handlers, and which response they choose | `server/src/app.rt`, written against `crates/ironwire` | no |

## Configuration

`server --config FILE` reads its settings from a file such as
[`ironwire.conf`](ironwire.conf): `key = value` lines, comments (`#`) and
blank lines, read by the proven parser of `crates/config`. The server
refuses to start (exit status 2) if a line is not of the format, if `mode`
is not `threads` or `epoll`, or if `workers` is not a number. Keys:
`address` (default `127.0.0.1:8080`), `mode` (default `threads`),
`workers` (default 4, for `epoll`), `access_log` (`on` or `off`, default
`off`), `idle_seconds` (1 to 3600, default 10: a connection without a
byte for this long is closed), `static_dir` (an absolute folder; see
below), `metrics` (`on` or `off`, default `off`), `cors_origin` (see below). The arguments `server [ADDRESS]
[threads | epoll WORKERS]` still work.

## Static files

With `static_dir = /srv/site`, `GET /static/NAME` answers the file
`/srv/site/NAME`, and `GET /static/DIR/` the file `DIR/index.html`. NAME
must pass `paths::safe`, proven to hold no `.` or `..` segment, no hidden
file (`.env`, `.git`) and only letters, digits, `.`, `-`, `_` and `/`;
anything else, a folder, a missing file or one over 16 MiB is a 404. The
media type comes from the extension, with `X-Content-Type-Options:
nosniff`. The folder is the operator's: a symbolic link inside it is
followed.

## CORS

With `cors_origin = https://app.example.com`, a request whose `Origin`
is exactly that origin gets `Access-Control-Allow-Origin` with it and
`Vary: Origin`, on static files and routes; another origin gets neither.
An `OPTIONS` preflight from that origin (with
`Access-Control-Request-Method`) is answered 200 with the methods GET,
POST, PUT, PATCH and DELETE, the headers `Content-Type` and
`Authorization`, and a max age of 600 s. `cors_origin = *` allows any
origin; credentials are never allowed. Without the setting the server
sends no CORS field.

## Metrics

With `metrics = on`, `GET /metrics` answers counters in the Prometheus
text format: answers by status class (`ironwire_requests_total{class="2xx"}`
and the others), requests refused before they could be read
(`ironwire_refused_total`), connections accepted
(`ironwire_connections_total`) and whether a stop has begun
(`ironwire_stopping`). The route is for the operator: keep it off the
public side of the proxy (the `deploy/Caddyfile` answers 404 for it).

## Access log

With `access_log = on`, the server writes one line per answer to
standard error:

    w1-17-3 GET "/users/42" 200 81

The request ID (`w1-17-3`: worker 1, its 17th connection, its 4th request;
`t` instead of `w` in `threads` mode), the method and the path, escaped
by `crates/accesslog` (any byte that is not printable ASCII, and `"` and
`\`, are written `\xHH`: proven to leave no LF, CR or quote), the status
and the bytes of the answer. A request refused before it could be read
(400, 413) is logged too, with `-` for its method and path:

    t0-2-0 - "-" 400 105

Lines are written once per batch of answers, not per request.

## Stopping

On SIGTERM or SIGINT (`docker stop`, Ctrl-C) the server stops gracefully:

1. It stops accepting: the listening socket is closed, and new
   connections are refused.
2. Connections with nothing in flight are closed at once. A request in
   flight is finished and answered with `Connection: close` (the
   connection machine of `crates/lifecycle` is told the request asks to
   close, and decides as for any close).
3. The process exits once every connection is done, or after 12 s.

`GET /ready` answers 200 `ready`, and 503 `stopping` once a stop has
begun, so that a load balancer can take the server out first
(`/health` stays 200 while the process is up).

## Behaviour

- Two modes. `threads` (the default): one thread per connection, with
  `idle_seconds` (10 s by default) as read and write time limits (reads wait 1 s at a time, so that a stop
  is seen quickly). `epoll WORKERS` (`src/events.rt`): WORKERS
  event loops on nonblocking sockets, at most 4,096 connections each, idle
  connections closed after `idle_seconds` (10 s by default).
- Keep-alive, pipelined requests (the bytes after `end` are kept for the
  next request). A connection carries at most 1,000 requests; the
  1,000th is answered with `Connection: close` (`lifecycle::MAX_REQUESTS`),
  and a client connects again, as it does with nginx's
  `keepalive_requests`.
- A request (head and body) may take at most 64 KiB; a larger one gets 413
  and the connection closes. The head limits are the proven ones (8 KiB
  line, 100 fields, 16 KiB of fields).
- An invalid request (including every ambiguous framing) gets 400, or 414
  when the request line is over 8 KiB, or 505 for another major version of
  HTTP, and the connection closes, after the server stops writing and drains what the
  client still sends, so that the client can read the 400.
- Persistence follows RFC 9112, section 9.3, by `connection::persistent`:
  a `close` option in a `Connection` field closes the connection after the
  answer (with `Connection: close`); HTTP/1.1 stays open otherwise;
  HTTP/1.0 stays open only with `keep-alive`, and is then answered with
  `Connection: keep-alive`.
- An HTTP/1.1 request without a `Host` field, or any request with more
  than one, gets 400 (RFC 9112, section 3.2); the connection goes on, since
  the request was read whole.
- An absolute-form target (`GET http://host/path`) is routed by its path
  (RFC 9112, section 3.2.2).
- `HEAD` is answered as `GET` without the body: same status and fields,
  `Content-Length` included (RFC 9110, section 9.3.2).
- One empty line (CRLF) before a request is skipped (RFC 9112, section
  2.2); a second one makes the request invalid.
- A method that no route has gets 501 (RFC 9110, section 9.1); a method
  that some route has, but not this path's, gets 405. A request line with
  another major version of HTTP, such as `HTTP/2.0`, gets 505.
- Chunk extensions are skipped as RFC 9112 (section 7.1.1) asks, strictly:
  see `docs/spec-body.md`.
- `scripts/conform.sh` checks 42 cases from RFC 9112 and RFC 9110 in both
  modes; `docs/benchmarks.md` lists what is not met and why.

## Writing an application

The application is `src/app.rt`, and it uses nothing but the handler API
of `crates/ironwire`:

- `ROUTES`: one route per line, such as `GET /users/:id`.
- `handle(req: &Request) -> Response`: `req.route` is the line that
  matched; `req.param(k)`, `req.param_number(k)`, `req.query(key)`,
  `req.query_decoded_len(key)` and `req.body` give the rest.
- `Response::text`, `json`, `bytes`, `bad_request`, `new(code, reason,
  type, body)`, and `header(name, value)`, which refuses a name or value
  that could inject a field.

Unknown paths get 404 and known paths with another method 405 before the
application is called. To write another application, change `app.rt`
and nothing else.

## Demo routes

    GET  /             a line of text
    GET  /health       ok
    GET  /users/:id    {"id":N}, 400 if the id is not a number
    POST /echo         the body, from Content-Length or chunked
    GET  /search?q=…   how many bytes q decodes to, 400 on bad encoding

## Run it

    bazel run -c opt //server -- 127.0.0.1:8080
    bazel run -c opt //server -- 127.0.0.1:8080 epoll 4
    curl -i http://127.0.0.1:8080/users/42
    curl -i -X POST -H 'Transfer-Encoding: chunked' --data-binary hello http://127.0.0.1:8080/echo

    bazel run -c opt //server -- --config $PWD/server/ironwire.conf

`scripts/load.sh` runs it under load, `scripts/fuzz.sh` sends it mutated
requests and `scripts/conform.sh` checks it against RFC 9112; see
`docs/benchmarks.md`. [`deploy/`](../deploy/README.md) runs it in a
container behind HTTPS.

## Known limits

- In `threads` mode, many slow clients (slowloris) can hold many threads
  for up to 10 s each, with no cap. The `epoll` mode caps connections and
  costs no thread per connection, but a slow client still holds a 64 KiB
  buffer until it is idle for 10 s.
- No `Date` field: RFC 9110 (section 6.6.1) asks an origin server with a
  clock to send one. The reverse proxy of `deploy/` (Caddy) adds it.
- No TLS, no `Expect: 100-continue`,
  no response streaming. This is a demo of the proven parts, not a
  production server.
