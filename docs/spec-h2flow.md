# Specification: HTTP/2 flow control

This document explains in plain English what `crates/h2flow/specs/Lib.antt`
says. The AnTT file is the reference; this text is a reading aid. Source:
[RFC 9113](https://www.rfc-editor.org/rfc/rfc9113), sections 5.2 and 6.9.

A receiver says how many bytes of DATA it is ready to take: the window. There is one for each
stream and one for the whole connection, in each direction. **No server uses it yet**: in
`ironwire-web` the crate `h2` keeps the windows.

## A window

`Window` has three numbers. It holds `room - debt` bytes, and one of the two is always 0. A window
can be below zero: when SETTINGS makes it smaller than what was already sent (section
6.9.2), the difference is a debt, which updates pay before anything may be sent again. `initial` is the
SETTINGS_INITIAL_WINDOW_SIZE that it counts from.

| Function | When | Result |
|---|---|---|
| `start` | a stream or a connection begins | `initial` bytes of room |
| `take` | DATA with `size` bytes | `size` less, or `None` if there is no room for them. An empty frame always fits |
| `give` | WINDOW_UPDATE | `size` more; `Zero` for an update of 0 (PROTOCOL_ERROR); `Over` if the window would be over 2^31 - 1 (FLOW_CONTROL_ERROR) |
| `set_initial` | SETTINGS_INITIAL_WINDOW_SIZE changes | moved by the difference; `None` if the value or the window would be over 2^31 - 1 (FLOW_CONTROL_ERROR of the connection) |
| `sendable` | before a DATA frame is sent | the most that fits in the window of the connection, in that of the stream, in a frame, and in what there is to send |

## The rules (`proofs/Rules.antt`)

The first four hold for every list of events, however long, from a new window of 2^31 - 1 bytes
at most (`specs/History.antt` says what a list of events leads to).

- `stays-good`: the window is never above 2^31 - 1, nor below minus that, and one of `room` and `debt` is 0.
- `adds-up`: it holds the initial size, as last set, and all that updates gave, less all
  that was sent.
- `never-beyond`: all the DATA sent, with a frame that `take` accepts, is at most the initial size and all that
  updates gave. Only an empty frame can go when the window is below zero.
- `smaller-is-fine`: `set_initial` never refuses a smaller size.
- `sendable-fits`, `room-is-enough`, `sendable-goes-on`: `take` accepts what `sendable` says, on both windows; and
  that is not 0 while there is something to send and room for it.

## Choices

- **The caller keeps the windows**, one for each stream and one for the connection, and uses both for each
  DATA frame. It is not proven here that it does. DATA that is dropped still
  counts for the window of the connection (section 6.9).
- **What counts is all that follows the head of the frame**, padding included.
- **For what a client sends**, the server changes `initial` only once the client has acknowledged its
  SETTINGS, since the client may use the old size until then.
- **When to give, and how much, is not here.** Nor is it whether a client that never gives
  any room is cut off, which takes a time limit.
