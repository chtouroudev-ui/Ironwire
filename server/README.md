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
| Which route? 404 or 405? | `router::dispatch` | yes |
| Path parameter, number | `router::param`, `router::parse_number` | yes |
| Query value, percent-encoding | `router::query_value`, `router::check_value` | yes |
| Chunked data | `body::chunk_size` | yes |
| The handlers and the response bytes | `server/src/main.rt` | no |

## Behaviour

- One thread per connection, keep-alive, pipelined requests (the bytes
  after `end` are kept for the next request).
- A request (head and body) may take at most 64 KiB; a larger one gets 413
  and the connection closes. The head limits are the proven ones (8 KiB
  line, 100 fields, 16 KiB of fields).
- An invalid request (including every ambiguous framing) gets 400 and the
  connection closes, after the server stops writing and drains what the
  client still sends, so that the client can read the 400.
- 10 s read and write time limits. HTTP/1.0 requests are answered with
  `Connection: close`; the `Connection` field itself is not read yet.

## Demo routes

    GET  /             a line of text
    GET  /health       ok
    GET  /users/:id    {"id":N}, 400 if the id is not a number
    POST /echo         the body, from Content-Length or chunked
    GET  /search?q=…   how many bytes q decodes to, 400 on bad encoding

## Run it

    bazel run -c opt //server -- 127.0.0.1:8080
    curl -i http://127.0.0.1:8080/users/42
    curl -i -X POST -H 'Transfer-Encoding: chunked' --data-binary hello http://127.0.0.1:8080/echo

`scripts/load.sh` runs it under load; see `docs/benchmarks.md`.

## Known limits

- One thread per connection: many slow clients (slowloris) can hold many
  threads for up to 10 s each. There is no cap on connections.
- No TLS, no `Connection: close` from the client, no `Expect: 100-continue`,
  no response streaming. This is a demo of the proven parts, not a
  production server.
