# crates

Proven Rattle crates, one directory per building block; see
[docs/architecture.md](../docs/architecture.md).

- `request_line/`: the HTTP/1.1 request line (milestone 1).
- `headers/`: HTTP/1.1 header fields (milestone 2).
- `request/`: a whole request: the head (milestone 2), then the body (milestone 3).
- `body/`: the request body: its framing, with no ambiguous request accepted, and chunked bodies (milestone 3).
- `router/`: picking a handler from the method and the path, and checking parameters (milestone 4).
- `h2frame/`: the head of an HTTP/2 frame, and where its content is without padding; no server uses it yet.
- `hpack/`: the integers and strings of HPACK, which compresses the fields of HTTP/2, and the start of its field lines; no server uses it yet.
- `huffman/`: the Huffman code of those strings; no server uses it yet.
- `h2conn/`: the streams of an HTTP/2 connection and their limits; no server uses it yet.
- `h2field/`: which fields make an HTTP/2 request; no server uses it yet.
- `h2flow/`: the windows of HTTP/2 flow control; no server uses it yet.
- `h2message/`: the host and the length that an HTTP/2 request says twice; no server uses it yet.
- `h2stream/`: the states of an HTTP/2 stream; no server uses it yet.
- `hpackblock/`: a whole block of HPACK fields, with a bound; no server uses it yet.
- `hpacktable/`: the static and dynamic tables of HPACK; no server uses it yet.
