# Guarantee card: `crates/h2frame`

_Written by `scripts/cards.py` from the sources and the build's outputs; do not edit. `docs/trust.md` says what each claim rests on._

| | |
|---|---|
| Rule | `rattle_library`, proofs checked |
| Compiler | `rattle 178810e5606b0129` (the fingerprint the build records) |
| Target | `x86_64-linux` |
| Verdicts made | `tests_harness.verdict`, `tests_io_harness.verdict` (the test programs, which hold the whole crate) |
| Axioms | none: no verdict lists one (`*.verdict.axioms`) |
| Admitted or postulated | none in `src/`, `specs/` or `proofs/` |
| IO | `specs/Allows.antt`, proven by the build: `tests`: `unrestricted`; every other function: `no_more` |
| Tests | 5 `#[test]` functions, proven like the rest |

## Public functions

`#[total]`: always returns, never panics. `#[never_panics]`: never panics. Each clause below is a theorem the build checks; a function with no clause and no mark still has Rattle's memory and type safety.

### `byte`

Byte `i` of `buf`.

Marks: `#[total]`

```
pub fn byte(buf: &[u8], i: usize) -> u8
    requires { i < length buf.now }
    ensures { result ≡ specs.byte buf.now i }
```

### `parse_head`

Reads the head of a frame at the start of `buf`.

Marks: `#[total]`

```
pub fn parse_head(buf: &[u8]) -> Head
    ensures { result ≡ specs.parse_head buf.now }
    ensures in_bounds {
        (n k f s : ℕ) → result ≡ types.Head.Complete n k f s
        → (9 ≤ length buf.now) × (n < 16777216) × (s < 2147483648)
    }
    ensures settled {
        ¬ (specs.parse_head buf.now ≡ types.Head.Partial)
        → (more : List ℕ) → specs.parse_head (buf.now ++ more) ≡ specs.parse_head buf.now
    }
```

### `size_ok`

Whether a payload of `len` bytes can be one of a frame of type `kind`.

Marks: `#[total]`

```
pub fn size_ok(len: usize, kind: u8, flags: u8) -> bool
    ensures { result ≡ specs.size_ok len kind flags }
```

### `stream_ok`

Whether a client may send a frame of type `kind` on `stream`.

Marks: `#[total]`

```
pub fn stream_ok(kind: u8, stream: usize) -> bool
    ensures { result ≡ specs.stream_ok kind stream }
```

### `check`

What the head of a frame from a client says, when the server allows payloads of `max` bytes (its SETTINGS_MAX_FRAME_SIZE).

Marks: `#[total]`

```
pub fn check(max: usize, len: usize, kind: u8, flags: u8, stream: usize) -> Check
    ensures { result ≡ specs.check max len kind flags stream }
```

### `parse_frame`

Reads the frame at the start of `buf`, from a client, when the server allows payloads of `max` bytes.

Marks: `#[total]`

```
pub fn parse_frame(max: usize, buf: &[u8]) -> Frame
    ensures { result ≡ specs.parse_frame max buf.now }
    ensures in_bounds {
        (n k f s : ℕ) → result ≡ types.Frame.Complete n k f s → (9 + n ≤ length buf.now) × (n ≤ max)
    }
    ensures settled {
        ¬ (specs.parse_frame max buf.now ≡ types.Frame.Partial)
        → (more : List ℕ) → specs.parse_frame max (buf.now ++ more) ≡ specs.parse_frame max buf.now
    }
```

### `is_padded`

Whether a payload starts with the length of its padding: PADDED (0x08) of DATA and HEADERS.

Marks: `#[total]`

```
pub fn is_padded(kind: u8, flags: u8) -> bool
    ensures { result ≡ specs.is_padded kind flags }
```

### `front`

How many bytes of a payload come before its content: the length of the padding, and the priority of HEADERS, each if there is one.

Marks: `#[total]`

```
pub fn front(kind: u8, flags: u8) -> usize
    ensures { result ≡ specs.front kind flags }
```

### `content`

Finds the data of DATA (0), and the part of a field block that is in HEADERS (1) or CONTINUATION (9). `payload` is the whole payload of the frame.

Marks: `#[total]`

```
pub fn content(kind: u8, flags: u8, payload: &[u8]) -> Content
    ensures { result ≡ specs.content kind flags payload.now }
    ensures in_bounds {
        (s n : ℕ) → result ≡ types.Content.At s n → s + n ≤ length payload.now
    }
```
