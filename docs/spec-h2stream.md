# Specification: the states of an HTTP/2 stream

This document explains in plain English what `crates/h2stream/specs/Lib.antt`
says. The AnTT file is the reference; this text is a reading aid. Source:
[RFC 9113, section 5.1](https://www.rfc-editor.org/rfc/rfc9113#section-5.1).

It is one stream that a client opened, as its server sees it. **No server uses it
yet**: in `ironwire-web` the crate `h2` keeps the states of streams.

## The states

| State | Name in the RFC | Counts as open (5.1.2) |
|---|---|---|
| `Idle` | idle | no |
| `Open` | open | yes |
| `Local` | half-closed (local): the server has ended its answer | yes |
| `Remote` | half-closed (remote): the client has ended its request | yes |
| `Ended` | closed: both have ended | no |
| `Reset` | closed: the server sent RST_STREAM | no |
| `Gone` | closed: the client sent RST_STREAM | no |

The RFC has one closed state, but what may still arrive depends on how the stream was
closed, so here there are three. There are no reserved streams, since the server
never pushes. CONTINUATION frames are a part of their HEADERS.

## What the client sends (`receive`)

"end" is the flag END_STREAM.

| State | HEADERS, DATA | RST_STREAM | WINDOW_UPDATE |
|---|---|---|---|
| `Idle` | HEADERS: `Open`, or `Remote` with end. DATA: `Fail(Protocol)` | `Fail(Protocol)` | `Fail(Protocol)` |
| `Open` | `Open`, or `Remote` with end | `Gone` | taken |
| `Local` | `Local`, or `Ended` with end | `Gone` | taken |
| `Remote` | `Refuse` | `Gone` | taken |
| `Ended` | `Fail(Closed)` | `Skip` | `Skip` |
| `Reset` | `Skip` | `Skip` | `Skip` |
| `Gone` | `Fail(Closed)` | `Fail(Closed)` | `Fail(Closed)` |

PRIORITY may come in any state and is always `Skip`.

`Fail` ends the connection, `Refuse` resets the stream with STREAM_CLOSED, and `Skip` drops the
frame. A frame that is dropped still counts for the connection: HEADERS go through
HPACK, whose table they may change, and DATA uses up the window of the connection.

## What the server sends (`send`)

HEADERS and DATA only in `Open` and `Remote`; with end they lead to `Local` and `Ended`.
RST_STREAM and WINDOW_UPDATE in `Open`, `Local` and `Remote`. Anything else is `None`: it must not
be sent.

## The rules (`proofs/Rules.antt`)

Each is proven for every state and every frame.

- `content-in-time`: HEADERS or DATA are only taken from a client that has not
  ended its request, on a stream that is not closed.
- `stays-silent`, `end-is-heard`: after END_STREAM the client has ended, and nothing that it sends
  changes that.
- `stays-closed`, `closed-takes-none`, `closed-sends-none`: a closed stream stays closed, takes no
  frame and sends none.
- `no-answer-twice`: after the end of its answer the server sends no more HEADERS or DATA.
- `opened-by-headers`, `send-opens-none`: a stream starts to count as open only by HEADERS on an idle one.

## Choices

- **On a closed stream, a frame that the client must not send ends the connection.** The RFC
  allows that (MAY), except for what can still be on its way, which is dropped.
- **RST_STREAM and WINDOW_UPDATE on `Ended` are dropped for ever**, not for a short time only.
- **Only states.** Which numbers streams may have, how many may be open and how many
  may be reset is in [`h2conn`](spec-h2conn.md). Windows are in [`h2flow`](spec-h2flow.md). Whether HEADERS and DATA make a well-formed
  request (section 8.1), such as trailers without END_STREAM, is
  [still to come](../ROADMAP.md#http2-proven-step-by-step).
