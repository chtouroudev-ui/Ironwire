# crates

Proven Rattle crates, one directory per building block; see
[docs/architecture.md](../docs/architecture.md).

- `request_line/`: the HTTP/1.1 request line (milestone 1).
- `headers/`: HTTP/1.1 header fields (milestone 2).
- `request/`: a whole request head, the line then the headers (milestone 2).
- `body/`: the request body and how its length is known (phase 3, in progress).
