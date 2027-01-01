# Guarantee card: `crates/h2flow`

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
| Tests | 3 `#[test]` functions, proven like the rest |

## Public functions

`#[total]`: always returns, never panics. `#[never_panics]`: never panics. Each clause below is a theorem the build checks; a function with no clause and no mark still has Rattle's memory and type safety.

### `start`

A new window. `initial` is `MOST` at most; for a whole connection it is always 65535.

Marks: `#[total]`

```
pub fn start(initial: usize) -> Window
    ensures { result ≡ specs.start initial }
```

### `take`

The window after a DATA frame with `size` bytes after its head, or `None` if they do not fit: it must not be sent, or is a FLOW_CONTROL_ERROR of the sender.

Marks: `#[total]`

```
pub fn take(window: Window, size: usize) -> Option<Window>
    ensures { result ≡ specs.take window size }
```

### `give`

A WINDOW_UPDATE gives `size` bytes.

Marks: `#[total]`

```
pub fn give(window: Window, size: usize) -> Given
    ensures { result ≡ specs.give window size }
```

### `set_initial`

SETTINGS_INITIAL_WINDOW_SIZE is now `initial`. It moves the window of every stream, never that of the connection. `None` ends the connection with FLOW_CONTROL_ERROR.

Marks: `#[total]`

```
pub fn set_initial(window: Window, initial: usize) -> Option<Window>
    ensures { result ≡ specs.set_initial window initial }
```

### `sendable`

How many of `want` bytes may go in the next DATA frame of a stream, with `frame` as SETTINGS_MAX_FRAME_SIZE. Then `take` them from both windows.

Marks: `#[total]`

```
pub fn sendable(conn: Window, stream: Window, want: usize, frame: usize) -> usize
    ensures { result ≡ specs.sendable conn stream want frame }
```
