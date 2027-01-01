# Study: HTTP/2 in Ironwire

Point 4 of the backlog in [ROADMAP.md](../ROADMAP.md) asks for a study
before any HTTP/2 code: what would be worth proving, how it would fit the
crates there are, how large the work is, and whether to build it at all,
given that the reverse proxy in front already speaks HTTP/2.

**Recommendation: do not build it now.** HTTP/2 would give the deployed
path almost nothing. It would roughly double the proven core, and it would
move the hardest part of HTTP/2 to defend, limits on what a client can make
the server do, from a proxy that is maintained and patched for exactly that
into this project. The conditions under which this should be reopened are
at the end.

**Since 2026-12-23, the Rust framework has HTTP/2 as an option**, with the
crate `h2` instead of anything proven:
[framework/README.md](../framework/README.md#http2). That is for servers that
have no proxy in front. It does not change the recommendation, which is about
HTTP/2 written and proven in Rattle: it stays "not now".

**Since 2026-12-28, the work has begun**, at the owner's request and in small
steps, in the order of [ROADMAP.md](../ROADMAP.md#http2-proven-step-by-step).
The reasons below against it have not changed: it is about proving more of what
already runs, not about a new feature.

## Where HTTP/2 would sit

Today a browser speaks HTTP/2 (or HTTP/3) over TLS to Caddy
([deploy/Caddyfile](../deploy/Caddyfile)), and Caddy speaks HTTP/1.1 to
Ironwire on the same host. By default, Caddy's `reverse_proxy` talks
HTTP/1.1 to a cleartext upstream. HTTP/2 without TLS (`h2c`) is an option
there that Caddy's documentation marks experimental, and one upstream cannot
get both HTTP/1.1 and h2c.

So HTTP/2 in Ironwire could mean one of two things:

1. **h2c behind the proxy.** The browser sees no difference: it already gets
   HTTP/2 from Caddy. The gain is on the hop from Caddy to Ironwire, which
   is a local socket: fewer connections and compressed header fields. Both
   matter little there. `server/`'s keep-alive mode already serves several
   hundred thousand requests a second over a few connections
   ([benchmarks](benchmarks.md)).
2. **Ironwire at the edge.** That needs TLS and ALPN, which the roadmap
   leaves out ("Not planned: TLS, QUIC and cryptography in Rattle").

The one real use of option 1 is gRPC, which needs HTTP/2 end to end and
trailers. Nothing in Ironwire's plan serves gRPC. (Since 2026-12-24, `ironwire-grpc` does, on the unproven
HTTP/2 of `ironwire-web`.)

## What would be worth proving

If it were built, these are the parts where a proof says something a test
cannot. Each would be a crate of its own, in the style of the crates that
exist: total functions equal to a spec written as a machine over bytes.

| Part | RFC | What to prove | Closest crate today |
|---|---|---|---|
| Frame header | RFC 9113 §4.1 | the 9-byte header read as length (24 bits, at most `SETTINGS_MAX_FRAME_SIZE`), type, flags and a 31-bit stream id; the payload proven inside the buffer; the reserved bit ignored | `request_line` |
| HPACK decoder | RFC 7541 | prefix integers that cannot overflow; string literals, Huffman decoding included (257 codes; padding over 7 bits, or not all ones, is an error); the 61-entry static table; the dynamic table, whose size (name + value + 32 per entry) never exceeds the limit, with eviction; a bound on the total header list | `headers`, `json` (machines over bytes) |
| Field rules | RFC 9113 §8.2 | every decoded field obeys the rules that `headers::field_ok` already proves for HTTP/1.1 (no CR, LF or NUL), plus lowercase names, pseudo-header fields first and only once, and no connection-specific fields (`Connection`, `Transfer-Encoding`, ...) | `headers`, `response` (round trip) |
| Stream machine | RFC 9113 §5.1 | idle, open, half-closed and closed, like `lifecycle`: no frame accepted on a closed stream; at most `SETTINGS_MAX_CONCURRENT_STREAMS` open; CONTINUATION frames only right after HEADERS on the same stream, with a bounded total; a bounded number of resets in a window, from either side | `lifecycle` |
| Flow control | RFC 9113 §5.2, §6.9 | windows stay within 0 to 2^31 - 1; a WINDOW_UPDATE of 0 is an error; nothing is sent beyond the peer's window | none |
| Request mapping | RFC 9113 §8.3.1 | `:method`, `:path`, `:scheme` and `:authority` handed to `router::dispatch` as today; the sum of DATA frames equal to `Content-Length` when it is there (`body::parse_length`) | `router`, `body` |
| HPACK encoder | RFC 7541 §6.2 | literal fields without indexing or Huffman: trivially the bytes of the spec, and read back by the decoder | `response` |

The stream machine is where the bounds of the last three years of HTTP/2
attacks belong. All three are about resources, not parsing:

- **Rapid Reset** (CVE-2023-44487): a client opens and resets streams
  without end.
- **CONTINUATION flood** (2024): a client sends header frames with no end.
- **MadeYouReset** (CVE-2025-8671): a client makes the server reset streams
  itself, with a WINDOW_UPDATE of 0 or DATA on a closed stream, which got
  around the defences against Rapid Reset.

A proof can state that the machine keeps each of these counts under a
limit. It cannot choose the limits, or show that they are low enough for
the machine the server runs on. That stays tuning and load testing, as for
`server/` today.

Left out, as in most servers: priorities (RFC 9113 made them optional),
server push (a server can simply never push), and the TLS and ALPN of
option 2.

## How it would fit

- **New crates:** `h2frame`, `hpack` and `h2stream`, with flow control in
  `h2stream`. `router` and `body` would be used as they are. The field
  rules would share the specs of `headers`, so that HTTP/1.1 and HTTP/2
  refuse the same field values, and an HPACK encoder would go next to the
  writers of `response`.
- **Unchanged:** `request_line`, `request` and `lifecycle` are HTTP/1.1
  only, and stay so.
- **The I/O layer:** `server/` reads one request at a time per connection.
  HTTP/2 multiplexes streams on one connection, so it would need a loop of
  its own, unproven like today's. A program in the style of `oneconn`, one
  process per h2c connection, could keep the "own I/O proven" claim, at the
  cost of a process for each connection.
- **The Rust side:** `ffi/` and `framework/` would need the new functions
  exported. `framework/` runs on Tokio, whose ecosystem already has `h2`;
  there, a proven HPACK would replace a well-tested library.

## Size of the work

For scale, each proven crate so far has 170 to 620 lines of code and 300
to 860 lines of specs and proofs (`request_line` 247 and 495, `lifecycle`
169 and 317, `router` 617 and 856). In units of one such crate:

| Piece | Units | Why |
|---|---|---|
| Frame header | 1 | a fixed layout, like the request line |
| HPACK decoder | 3 to 4 | Huffman as a machine over bits, with its padding rules; the dynamic table's size invariant across insertions and evictions; a bounded header list |
| Field rules, request mapping, encoder | 1 to 2 | mostly reuse, but the pseudo-header rules are new |
| Stream machine and flow control | 2 | `lifecycle` was 1; this has more states, per-stream windows and attack counters |
| I/O loop, unproven | 1 to 2 | multiplexing, timeouts and the limits above |
| Conformance and abuse testing | 1 | `h2spec`, an outside program, which needs the person's go-ahead to download and run, and a load test of the attacks above |

That is 9 to 12 units, about as much as the 13 crates of phases 1 to 9 put
together.

## Recommendation and when to reopen

Do not build it now. The proxy already gives browsers HTTP/2, the hop
behind it gains next to nothing, and keeping the server safe from HTTP/2's
resource attacks is ongoing work that Caddy's maintainers already do. The
same effort buys more spent on the backlog's other points: time limits for
`oneconn`, and a limit that can name the descriptor of a read.

Reopen it if one of these becomes true:

- an application needs gRPC, or anything else that needs HTTP/2 end to end;
- Ironwire has to run without a proxy in front, which would bring TLS back
  first;
- the hop from proxy to server is shown to be a bottleneck by a measurement,
  not by an estimate.

If only one piece were wanted, the HPACK decoder is the one that stands on
its own. It is a pure function over bytes, with a clear spec and a history
of bugs elsewhere. Even so, it protects nothing in the deployed path while
the proxy decodes HPACK.

## Sources

- RFC 9113 (HTTP/2) and RFC 7541 (HPACK).
- Caddy, [`reverse_proxy`](https://caddyserver.com/docs/caddyfile/directives/reverse_proxy):
  the default upstream versions, and h2c marked experimental.
- Cloudflare, [MadeYouReset](https://blog.cloudflare.com/madeyoureset-an-http-2-vulnerability-thwarted-by-rapid-reset-mitigations),
  and CERT/CC [VU#767506](https://www.kb.cert.org/vuls/id/767506).
