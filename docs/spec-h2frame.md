# Specification: the head of an HTTP/2 frame

This document explains in plain English what `crates/h2frame/specs/Lib.antt`
says. The AnTT file is the reference; this text is a reading aid. Source:
[RFC 9113, sections 4.1, 4.2 and 6](https://www.rfc-editor.org/rfc/rfc9113#section-4).

It is the first piece of HTTP/2 that is proven, and **no server uses it yet**:
`ironwire-web` reads frames with the crate `h2`.

## The head (`parse_head`)

    Length (24), Type (8), Flags (8), Reserved (1), Stream Identifier (31)

`parse_head` needs nine bytes. With fewer it answers `Partial`, otherwise
`Complete(len, kind, flags, stream)`, each number with its most significant
byte first. It is proven that `len < 2^24` and `stream < 2^31`.

The reserved bit is dropped, since it "MUST be ignored when receiving". Any
nine bytes are a head: what is wrong with one is the work of `check`.

## What a client may send (`check`)

`check(max, len, kind, flags, stream)` looks at a head alone, so a frame is
refused before its payload is read. `max` is the server's
`SETTINGS_MAX_FRAME_SIZE`.

| Type | Length | Stream |
|---|---|---|
| 0 DATA | at least 1 with PADDED | not 0 |
| 1 HEADERS | at least 1 with PADDED, 5 more with PRIORITY | not 0 |
| 2 PRIORITY | 5 | not 0 |
| 3 RST_STREAM | 4 | not 0 |
| 4 SETTINGS | a multiple of 6; 0 with ACK | 0 |
| 5 PUSH_PROMISE | | refused: a client cannot push (section 8.4) |
| 6 PING | 8 | 0 |
| 7 GOAWAY | at least 8 | 0 |
| 8 WINDOW_UPDATE | 4 | any |
| 9 CONTINUATION | any | not 0 |
| others | any | any: they are ignored (section 4.1) |

No frame is longer than `max`. A wrong length is `Bad(FrameSize)`
(FRAME_SIZE_ERROR), a wrong stream `Bad(Protocol)` (PROTOCOL_ERROR), and the
length is judged first.

`proofs/Rules.antt` states these rules again, one theorem for each, apart from
the way in which the spec looks for them.

### Choices

- **Each refusal ends the connection.** For a PRIORITY frame of another length,
  RFC 9113 asks for an error of the stream only, and allows an endpoint to treat
  an error of a stream as one of the connection (section 5.4.2). This is
  stricter than it has to be, and simpler.
- **Only what a head can say.** Not here: whether the stream is open, that
  CONTINUATION follows HEADERS, a padding longer than its frame, a
  WINDOW_UPDATE of 0, and the values of settings. They need the payload or the
  state of the connection.
- **Frames from a client.** A client would need another table, since a server
  may push.

## A whole frame (`parse_frame`)

`parse_frame(max, buf)` reads a head, checks it, and answers
`Complete(len, kind, flags, stream)` when the payload, `buf[9..9 + len]`, is
there too. It is proven that `9 + len ≤ length buf` and `len ≤ max`.

An answer other than `Partial` is proven to stay the same whatever bytes come
after (`specs/Stable.antt`), as for the parsers of HTTP/1.1.
