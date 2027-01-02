# Guarantee cards

_Written by `scripts/cards.py`; do not edit. Each card states what the build proves of one module; `docs/trust.md` says what the proofs rest on._

| Module | Rule | Axioms or admitted goals | IO | Functions with a contract or a mark |
|---|---|---|---|---|
| [`crates/accesslog`](accesslog.md) | `rattle_library` | none | allocations, no_more | 3 |
| [`crates/body`](body.md) | `rattle_library` | none | no_more | 10 |
| [`crates/config`](config.md) | `rattle_library` | none | no_more | 12 |
| [`crates/connection`](connection.md) | `rattle_library` | none | no_more | 6 |
| [`crates/h2conn`](h2conn.md) | `rattle_library` | none | no_more | 2 |
| [`crates/h2field`](h2field.md) | `rattle_library` | none | no_more | 6 |
| [`crates/h2flow`](h2flow.md) | `rattle_library` | none | no_more | 5 |
| [`crates/h2frame`](h2frame.md) | `rattle_library` | none | no_more | 9 |
| [`crates/h2message`](h2message.md) | `rattle_library` | none | no_more | 5 |
| [`crates/h2stream`](h2stream.md) | `rattle_library` | none | no_more | 3 |
| [`crates/headers`](headers.md) | `rattle_library` | none | no_more | 12 |
| [`crates/hpack`](hpack.md) | `rattle_library` | none | no_more | 6 |
| [`crates/hpackblock`](hpackblock.md) | `rattle_library` | none | no_more | 6 |
| [`crates/hpacktable`](hpacktable.md) | `rattle_library` | none | no_more | 6 |
| [`crates/huffman`](huffman.md) | `rattle_library` | none | no_more | 2 |
| [`crates/ironwire`](ironwire.md) | `rattle_library` | none | allocations, no_more | 0 |
| [`crates/json`](json.md) | `rattle_library` | none | no_more | 24 |
| [`crates/lifecycle`](lifecycle.md) | `rattle_library` | none | no_more | 4 |
| [`crates/paths`](paths.md) | `rattle_library` | none | no_more | 3 |
| [`crates/request`](request.md) | `rattle_library` | none | no_more | 2 |
| [`crates/request_line`](request_line.md) | `rattle_library` | none | no_more | 9 |
| [`crates/response`](response.md) | `rattle_library` | none | allocations, no_more | 15 |
| [`crates/router`](router.md) | `rattle_library` | none | allocations, no_more | 24 |
| [`oneconn`](oneconn.md) | `rattle_binary` | none | no_more | 10 |
| [`manyconn`](manyconn.md) | `rattle_binary` | none | no_more | 30 |
