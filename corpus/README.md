# corpus

Inputs shared by tests and benchmarks, one request line (sometimes followed
by header bytes) per file, as raw bytes:

- `valid/NNN.bin`: 101 lines that `parse_request_line` reads as `Complete`.
- `invalid/NNN.bin`: 104 lines that it reads as `Invalid`, covering every
  reason (`BadMethod`, `BadTarget`, `BadVersion`) and many single bad bytes.
- `expected.tsv`: the expected answer for each file.

Do not edit these files by hand. `scripts/gen_corpus.py` writes them, and
writes `crates/request_line/src/corpus.rt`, which checks the proven parser
against every file and checks that every strict prefix of each valid line
(4,240 prefixes) is `Partial`. The expected answers come from an independent
Python reading of `docs/spec-request-line.md`, in the same script.

Lines of 8 KiB and more are tested in `crates/request_line/src/tests.rt`.

`heads/` holds whole request heads (request line, header block, empty
line) in the same layout: 62 valid, 58 invalid, and `heads/expected.tsv`.
`scripts/gen_heads.py` writes them and `crates/request/src/corpus.rt`.

`chunked/` holds 51 valid chunked bodies (no trailers, no extensions) for
`scripts/bench.sh ROUNDS chunked`, written by `scripts/gen_chunked.py` with a
fixed seed.

`routes/` holds a route table of 25 routes (`table.txt`) and 200 requests
(`requests.txt`) for `scripts/bench.sh ROUNDS route`, written by
`scripts/gen_routes.py` with a fixed seed.
