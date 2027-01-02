# Study: can the proven crates replace `h2`?

[ROADMAP.md](../ROADMAP.md#http2-proven-step-by-step) left this question for after the steps of HTTP/2, with a
measurement. Today `ironwire-web` speaks HTTP/2 with the crate `h2`, and no server uses the proven ones.

**Recommendation: do not replace `h2`. Put the proven crates in front of it**, where they read the same bytes
first, and end the connection if they refuse something, or if `h2` then gives another request than the one they
have read. That closes the gap that [framework/README.md](../framework/README.md#http2) names today: nothing shows
that the client sent what `h2` has decoded.

## What `h2` does, and what is proven

`h2` 0.4.21 without its client and its test folder has about 20,000 lines, comments and unit tests in
its files included. The proven crates for HTTP/2 have about 2,100, contracts included.

| Work of `h2` | Proven crate | Missing for a replacement |
|---|---|---|
| reads the head of a frame | `h2frame` | |
| takes padding and priority out of HEADERS and DATA | `h2frame` | |
| reads SETTINGS, WINDOW_UPDATE and the other payloads | | all of it: small, and worth proving |
| decodes HPACK | `hpack`, `huffman`, `hpacktable`, `hpackblock` | |
| checks the fields of a request | `h2field`, `h2message` | trailers only in part (`h2field::trailer`) |
| states of a stream, limits of a connection | `h2stream`, `h2conn` | |
| flow control | `h2flow` counts | when to send WINDOW_UPDATE |
| writes frames, and encodes HPACK | | all of it |
| shares the connection between the answers that wait, each with its window | | all of it: the hardest part, and not one that the proofs here are made for |
| streams of bodies, both ways, on Tokio, with cancellation | | all of it: unproven Rust in any case |
| the client side, which the tests use | | `h2` stays for that |

So a replacement means to write the last rows anew. That is unproven code which waits, wakes up and shares
memory, where `h2` has years of use, of fuzzing and of fixes behind it. It is also where attacks such as Rapid Reset
and MadeYouReset hit. We would trade tested code for new code to get proofs around it, and the
proofs do not need that trade: what they say is about the bytes that come in.

## Measurements

[`bench/h2/run.sh`](../bench/h2/run.sh), on a cloud machine with 4 threads of an Intel Xeon at 2.3 GHz;
[all results](benchmarks/2027-01-02-h2/results.txt).

**HPACK.** Both decoders read the blocks that the encoder of `h2` writes, and give the same fields. Ours is timed
as Rust, the code of the crates without its contracts, so this compares how the two work. **It does not say how
fast the code is that Rattle's compiler makes.**

| A block | `h2` | Ours |
|---|---|---|
| 4 fields, the first of a connection (17 bytes) | 220 to 228 ns | 164 to 167 ns |
| the same again (4 bytes) | 125 to 133 ns | 62 to 63 ns |
| 18 fields as a browser sends them, the first (471 bytes) | 3,965 to 3,997 ns | 4,043 to 4,084 ns |
| the same again (57 bytes) | 971 to 991 ns | 812 to 822 ns |

- Ours reads the Huffman code bit by bit, and is still about as fast, since it copies into one
  buffer where `h2` makes a value for each field.
- **To decode each block twice costs about 1 µs for a request of a browser**, and 4 µs for the first one of a
  connection. In the [measurement of 2026-12-23](benchmarks.md#2026-12-23-http2-in-ironwire-web), on a faster
  machine, a request took 18 to 20 µs of processor time, and a new connection with one request 388 µs. So expect some
  percent, to be measured again with the real thing.

**What `h2` costs.** Instructions of the server for each `GET /` over TLS, outside the kernel:

| | HTTP/1.1 | HTTP/2 |
|---|---|---|
| all | 41,000 | 80,000 |
| in the code of `h2` itself | | 8,600 (11%) |

- HTTP/2 costs about twice as many instructions, but little of that is in `h2` itself. The rest is in the
  standard library, libc and other crates, which `h2` and `ironwire-web` both call; this does not say for whom.
- **So speed is no reason to replace it** that these numbers show.

## The plan

Each step is of use alone, and each is a pull request of its own.

1. **Heads of frames with `h2frame`**, in `Frames` of `ironwire-web/src/http2.rs`, which reads them unproven
   today. It goes with the next release, since it changes `ffi/`.
2. **The payload of HEADERS** (RFC 9113, section 6.2): a small proven crate or function that takes out
   padding and priority. It is the one proven piece that step 3 still needs. (Done: `content` in
   [`h2frame`](spec-h2frame.md#what-is-in-a-payload-content).)
3. **The fields of each request**: the same bytes go through `hpackblock`, `h2field` and `h2message` before
   `h2` sees them. What `h2` then gives has to be the same fields for the same stream, or the connection ends.
4. **The limits of a connection with `h2conn`**, in place of the counters that `ironwire-web` keeps by itself.

Gate for each: the tests of HTTP/2, of floods and h2spec pass as before, and the cost of a request is published.

What this would not show: that answers are written rightly, and that `h2` itself has no other fault, such as in
its memory or its flow control. The glue that hands the bytes to the proven crates stays unproven too.

## When to reopen

- `h2` is no longer maintained, or has a fault that the checks in front of it cannot keep out.
- Rattle gets asynchronous input and output, so that the connection itself could be proven.
