# Specification: the streams of an HTTP/2 connection

This document explains in plain English what `crates/h2conn/specs/Lib.antt`
says. The AnTT file is the reference; this text is a reading aid. Source:
[RFC 9113](https://www.rfc-editor.org/rfc/rfc9113), sections 4.3 (field blocks), 5.1.1
(stream numbers), 5.1.2 (how many are open), 6.10 (CONTINUATION) and 10.5 (denial of service).

It is what a server counts for one connection, whatever the state of each stream, which is
[`h2stream`](spec-h2stream.md). **No server uses it yet**: in `ironwire-web` the crate `h2` and
some code around it do this.

## What it bounds

| Attack | What the client does | The bound |
|---|---|---|
| Too many streams | opens streams and never ends them | `streams` open at once |
| Rapid Reset (CVE-2023-44487) | opens streams and resets them at once | `resets` more streams reset than ended well |
| MadeYouReset (CVE-2025-8671) | makes the server reset them | the same count, whichever side resets |
| CONTINUATION flood (2024) | sends a field block without end | `block` bytes for each block, with the 9 of the head of each frame, so that empty frames have an end too |

## What is counted

`Conn` has five numbers: the highest stream number so far (`last`), how many streams are open
(`active`), how many may still be reset (`spare`), the stream whose field block goes on (`block`, 0 if
none), and how many bytes that block may still take (`room`). A connection starts with
no stream and all its resets to spare.

## One step (`step`)

| Event | Result |
|---|---|
| HEADERS in the middle of a field block, or on a stream with an even number or 0 | `Fail(Protocol)` |
| HEADERS larger than `block` | `Fail(Calm)` |
| HEADERS on a number up to `last` | `Known`: the stream is in use, closed or passed over |
| HEADERS on a higher one, with fewer than `streams` open | `Open`: `last` is this number, one more is open |
| the same, with `streams` open | `Full`: `last` is this number, and it costs a reset; `Fail(Calm)` if none is left |
| CONTINUATION without a field block, or on another stream than it | `Fail(Protocol)` |
| CONTINUATION larger than `room` | `Fail(Calm)` |
| any other CONTINUATION | `Go`, with less room, or without a block after END_HEADERS |
| `Other`, any other frame | `Go`, or `Fail(Protocol)` in the middle of a field block |
| `Gone`, RST_STREAM from the client | costs a reset, `Fail(Calm)` if none is left; `Fail(Protocol)` in the middle of a field block |
| `Reset`, the server resets a stream | costs a reset, `Fail(Calm)` if none is left |
| `Ended`, a stream ended on both sides | one less is open, and one more reset to spare, up to `resets` |

`Fail(Calm)` is ENHANCE_YOUR_CALM.

## The rules (`proofs/Rules.antt`)

They hold for all limits and for every list of events, however long
(`specs/History.antt` says what a list of events leads to).

- `stays-within`: never more than `streams` streams open, never more than `resets` resets to spare, and
  never more than `block` bytes of room.
- `numbers-rise`: the streams that begin, or are refused, have odd numbers, each higher
  than all before it. So no stream begins twice.
- `resets-bounded`: the streams that were reset, by either side, or refused are at most `spare` at the
  start and one for each that ended well.
- `whole-block`: a field block takes at most `block` bytes, however many frames it comes in.
- `block-alone`, `block-bounded`: in the middle of a field block, any other frame of the client ends the
  connection, and each CONTINUATION takes from the room that is left.

## Choices

- **The caller says what happened.** The counts are right only if it reports each frame,
  each reset and each end once, and says rightly whether the stream was open. That is not proven here.
- **A reset costs the same on a stream that is closed.** The RFC lets RST_STREAM come late, and
  that is rare.
- **`Ended` gives one reset back, but does not save up.** After a million good requests, a client may
  still reset only `resets` streams in a row.
- **Limits are chosen elsewhere.** The proof says that they are kept, not that they are
  low enough for a machine. Time limits, and other floods (PING, SETTINGS, empty DATA), are not
  here either; windows are in [`h2flow`](spec-h2flow.md).
