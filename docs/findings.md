# Findings: the three research questions

Ironwire set out to answer three questions (see the README). This page
answers them with what the project measured and proved, up to `v0.6.0`
(2026-12-21); question 2 was measured again on 2026-12-23. Every number links to its raw data; every claim about a proof
points to the file that holds it. Where the evidence is thin, this page
says so.

## 1. Is the proven version as fast as an equivalent Rust implementation?

**Mostly yes, and on the hot path, faster.** Same machine (Intel i5-12400F),
same inputs, Rattle at O3 against Rust release builds
([docs/benchmarks.md](benchmarks.md)):

| Work | Proven Rattle | Rust | Ratio |
|---|---|---|---|
| Whole request heads (line, fields, empty line), 120 inputs | 74.2 ns | httparse 157.8 ns | Rattle about 2.1× faster |
| The same, before SIMD | 165.8 ns | httparse 158.8 ns | Rattle 4% slower |
| Chunked bodies, 51 inputs | 42.0 ns | httparse `parse_chunk_size` loop 39.6 ns | Rattle 6% slower |
| Routing, 25 routes, 200 requests | 51.4 ns | matchit 23.5 ns | Rattle about 2.2× slower |

**What the proof costs at run time: close to nothing.** A proven function
compiles to ordinary machine code; the contracts, invariants and lemmas
leave no trace in the binary. The differences in the table come from the
algorithms, not from the proofs:

- The header parser was 4% slower while it read one byte at a time, as
  httparse does without SIMD. Once it skipped header values 16 bytes at a
  time (`crates/headers`, `vchar_run`), it became twice as fast, and that
  step is proven too (`crates/headers/proofs/Fast.antt`).
- The router was slow because of its design: it read a text table line by
  line for every request, while matchit walks a radix tree built once. A
  proven SIMD search for line ends took it from 349 ns to 271 ns, and a
  proven index built once (which skips routes with the wrong number of
  `/`) to 65 ns. Comparing each literal segment in one pass, which stops
  at the first byte that differs, took it to 51 ns (December 22); a proven
  tree is what would close the rest of the gap.

**What the proof costs in design: real, and visible in the code.**

- *Loops carry fuel.* A proven `while` loop needs a measure that decreases.
  The parsers count down a `left` budget (`let mut left = len + 1`), and
  their specs take the same budget, so that code and spec unfold together.
- *Steps go in small proven helpers.* A loop whose body chose its step with
  an `if` was hard to prove; moving the step into a function with its own
  contract (`next`, `skip`) made the loop invariant easy.
- *Limits are explicit.* Numbers are bounded (`Content-Length` and decimal
  parameters below 10^18, chunk sizes below 2^64), because overflow has to
  be ruled out, not assumed away.

**What the proof costs in effort.** Across the five proven crates there are
about 1,130 lines of code, 750 lines of specification, 930 lines of proof
and 1,560 lines of tests (counting non-blank, non-comment lines). So roughly
1.5 lines of spec and proof per line of code. Most of the proof lines are
loop invariants and small lemmas about lists; most were found by the
checker's automation once the invariant was right.

**Caveats.** One machine, one compiler version, median of 20,000 rounds;
httparse and Rattle do not apply exactly the same rules, and the runs did
not compare their answers input by input. The numbers say "comparable" and
"twice as fast on this corpus", not more.

## 2. Do the proofs catch bugs that tests and fuzzing miss?

**Some, yes: 4 of the 51 planted bugs that the checker rejected got past
the tests, the conformance cases and the fuzzer. The fuzzer on its own
caught 13.** Measured on 2026-12-23; the raw answers and the table of every
bug are in
[`benchmarks/2026-12-23-mutants/`](benchmarks/2026-12-23-mutants/README.md).

**The experiment.** While the crates were proven, each step planted one or
more deliberate bugs and ran the checker again; every one was rejected,
with the contract or invariant that broke (each PR names its own). We took
the 51 of them that change code, not only a spec, and planted each again,
one at a time, in a copy of the repository where every crate is built with
`proved = False`, so that nothing stopped it from compiling. Then three
tools that do not read the proofs ran against it (`scripts/mutants.py`):

- **tests:** `bazel test //crates/...`, the crates' own `#[test]` functions;
- **conformance:** the RFC 9112 cases of `bench/rust/src/bin/conform.rs`,
  against the experimental server built with the bug;
- **fuzzer:** `bench/rust/src/bin/fuzz.rs`, 50,000 mutated requests with a
  fixed seed, against the same server. It checks framing, statuses,
  hangs, crashes, and answers looser than httparse.

A tool catches a bug when its answer differs from its answer on the
unmodified code.

| | Bugs caught, of 51 |
|---|---|
| Crate tests | 46 |
| Conformance cases | 20 |
| Fuzzer | 13 |
| Conformance or fuzzer (no hand-written expectations) | 24 |
| Any of the three | 47 |
| Only the proofs | **4** |

These numbers are for the tests as they were before the experiment.
Two JSON tests were added after it, and they now catch JS4 and JS7.

**The four that only the proofs caught:**

- **HD6**, stepping 15 bytes instead of 16 in the SIMD loop of
  `vchar_run`. It changes nothing a caller can see: the windows overlap,
  and every byte is still checked. No test can catch it; the checker
  refused it because the loop invariant no longer held as written. It is
  a bug in the proof's eyes, not in behaviour.
- **RT2**, `match_route` no longer checking that the path has a `/` where
  the pattern has one. A path shorter than the pattern then reads past its
  end. The server never hits it, because its index only tries routes with
  as many `/` as the path, and no test calls `match_route` with a shorter
  path.
- **JS4**, a raw `0x1F` accepted inside a JSON string.
- **JS7**, a JSON document accepted with containers still open, such as
  `[1`. The JSON tests have 29 invalid documents, and none of them is
  unclosed.

The two JSON bugs are real bugs a user could hit. The server does not
validate JSON per request, so neither the conformance cases nor the fuzzer
can reach them; only a test written for that exact input would, and now
one does.

**What the fuzzer found and missed.** It caught 13 bugs: every one that
made the server crash or lose the framing of a response (a wrong offset in
the request head, the router's index, the status line), four that made it
accept a byte httparse refuses (an empty method, DEL in a target or a
header value), and one that made it accept `HTTP/1.2`. It missed every bug whose answer is still well formed:
101 header fields accepted, trailing spaces kept in a value, a looser
`Content-Length` bound, a second `Content-Length` ignored, an off-by-one in
a route parameter or a query value, `HTTP/1.0` kept open. It also cannot
see crates the server does not use per request (JSON, configuration, the
access log, the 1000-requests limit). The conformance cases caught 11 bugs
that the fuzzer missed, because each case states the right answer; one of them, a
chunk-size line over 4 KiB, no crate test covers.

**Read these numbers with care.**

- **The tests are not independent of the proofs.** They were written in
  the same pull requests, often right after the checker refused a planted
  bug, so several were written to cover exactly that bug. 46 of 51 says
  that the tests now cover most of these bugs, not that tests alone would
  have found them first.
- **The bugs are the ones we thought of.** They are small, local edits
  chosen to see whether a contract bites, not a sample of real bugs.
- **One fuzzer, one seed, 50,000 cases.** It is a mutation fuzzer, not a
  coverage-guided one; a longer or smarter run may catch more. The
  earlier runs in [benchmarks.md](benchmarks.md) sent about 4 million
  mutated requests to the unmodified server and found no wrong answer;
  that tested the server, not these bugs.

**Wrong tests, caught by the proven code.** Twice, a hand-written test
expected the wrong answer (an offset of 22 instead of 21, and 40/45
instead of 39/44). The proven code was right, and the test was fixed. A
test is only as good as the expectation written in it.

**Properties that tests cannot cover.** Some theorems are about all inputs
at once: no request can be framed both by `Content-Length` and by chunked
encoding (`crates/body/proofs/NoSmuggling.antt`, the classic
request-smuggling bug), and a complete or invalid head stays so whatever
bytes arrive after it (`specs/Stable.antt`). Tests and fuzzers can sample
these; only the proof covers every buffer.

**What this does not show.** A proof is only as good as its spec: if the
spec misreads the RFC, the code faithfully does the wrong thing. That is
why each spec has a plain-English twin (`docs/spec-*.md`) and is listed as
trusted in [docs/trust.md](trust.md). Bugs planted in a spec (8 more in
the PRs) change no behaviour, so they were left out of this experiment.

## 3. Can these blocks serve as the base of a future backend engine?

**Yes for the parsing core; not yet for the rest.** The experimental server
(`server/`, unproven) wires the proven crates into a working HTTP/1.1
server with keep-alive and pipelining, in two modes (a thread per
connection, or `epoll` event loops). Under local load it answered about
700,000 to 1,000,000 small requests per second, gave **0 wrong answers in
more than 50 million requests**, answered abusive input with 400 or a
clean close, and stayed up after every run (`docs/benchmarks.md`, load
section). The proven code did not need to change to be used this way: the
server calls `parse_request`, `framing`, `parse_chunked`, `dispatch` and
`param` exactly as their contracts say.

What a real engine still needs, roughly in order:

1. **Proof at the edges.** The socket loop, timeouts and buffer handling
   in `server/` are unproven. Rattle has the system calls (`std::net`,
   raw `epoll`, all with `io` contracts), so this can move into proven code
   step by step, starting with "a response is only written for a complete
   request".
2. **A faster router.** The proven index made routing 4 times faster; a
   proven tree would make it independent of the table's size.
3. **The rest of HTTP/1.1.** The `Connection` field, `Expect: 100-continue`,
   responses (headers and chunked encoding on the way out), and limits that
   a deployment can set.
4. **Beyond HTTP/1.1.** TLS and HTTP/2 are out of scope for this project;
   an engine would use a proven or trusted library for them.

## In one paragraph

Proven HTTP parsing in Rattle can be as fast as the best Rust library, and
faster once it uses SIMD, which can be proven too; the proof shapes the
code but costs nothing at run time. The checker rejected every bug we
planted and caught two wrong tests, and it proves properties, such as "no
request smuggling", that tests can only sample. Planted again without the
proofs, 4 of those 51 bugs got past the tests, the conformance cases and
the fuzzer, and the fuzzer alone caught 13. The proven blocks already run a working
server without errors under load; the next steps toward an engine are
proving the server loop and replacing the line-by-line router.
