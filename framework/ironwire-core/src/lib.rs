//! Safe calls to Ironwire's request head parser, which is Rattle code in the
//! shared library `libironwire_core.so` (`ffi/` in this repository).
//!
//! UNPROVEN. The parser inside the library is proven as a Rattle crate, but
//! nothing here is: not this wrapper, not the exported function, and not the
//! joined library, which has no verdict. See `docs/trust.md`.
//!
//! Do not call it from a signal handler: Rattle does not allow that.

/// The C struct. `ffi/src/lib.rt` declares the same one; change both together.
#[repr(C)]
struct RawHead {
    status: u32,
    error: u32,
    method_len: usize,
    target_len: usize,
    version: usize,
    field_count: usize,
    end: usize,
}

unsafe extern "C" {
    fn ironwire_parse_head(bytes: *const u8, length: usize) -> RawHead;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    Http10,
    Http11,
}

/// Why a request head is invalid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadError {
    BadMethod,
    BadTarget,
    BadVersion,
    LineTooLong,
    BadField,
    TooManyFields,
    BlockTooLong,
}

/// Where the parts of a complete head are in the buffer that was parsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Complete {
    /// The method is `buf[..method_len]`.
    pub method_len: usize,
    /// The target is `buf[method_len + 1..][..target_len]`.
    pub target_len: usize,
    pub version: Version,
    pub field_count: usize,
    /// The head, its empty line included, is `buf[..end]`.
    pub end: usize,
}

/// What the start of a buffer says about a request head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Head {
    Complete(Complete),
    /// More bytes are needed.
    Partial,
    /// No more bytes can make this a valid head.
    Invalid(HeadError),
}

/// Reads a request head at the start of `buf`.
///
/// # Panics
///
/// If the library's answer is not one that the parser can give, as with a
/// library built from another version of `ffi/`.
#[inline]
pub fn parse_head(buf: &[u8]) -> Head {
    // SAFETY: the pointer and length are a live slice's, the function only
    // reads those bytes and keeps no pointer, and the struct is the same on
    // both sides. It may be called on any thread.
    let raw = unsafe { ironwire_parse_head(buf.as_ptr(), buf.len()) };
    match (raw.status, raw.error) {
        (0, 0) => {
            let version = match raw.version {
                10 => Version::Http10,
                11 => Version::Http11,
                _ => unknown(&raw),
            };
            // The parser's `in_bounds` contract, checked again on this side.
            let block = raw.method_len.checked_add(raw.target_len).and_then(|it| it.checked_add(12));
            if !block.is_some_and(|it| it <= raw.end && raw.end <= buf.len()) {
                unknown(&raw);
            }
            Head::Complete(Complete {
                method_len: raw.method_len,
                target_len: raw.target_len,
                version,
                field_count: raw.field_count,
                end: raw.end,
            })
        }
        (1, 0) => Head::Partial,
        (2, error) => Head::Invalid(match error {
            1 => HeadError::BadMethod,
            2 => HeadError::BadTarget,
            3 => HeadError::BadVersion,
            4 => HeadError::LineTooLong,
            5 => HeadError::BadField,
            6 => HeadError::TooManyFields,
            7 => HeadError::BlockTooLong,
            _ => unknown(&raw),
        }),
        _ => unknown(&raw),
    }
}

#[cold]
fn unknown(raw: &RawHead) -> ! {
    panic!(
        "libironwire_core.so gave an impossible answer: status {}, error {}, {} {} {} {} {}",
        raw.status, raw.error, raw.method_len, raw.target_len, raw.version, raw.field_count, raw.end
    )
}
