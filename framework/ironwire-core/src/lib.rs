//! Safe calls to Ironwire's HTTP parsers, router and response writers, which
//! are Rattle code in the shared library `libironwire_core.so` (`ffi/` in this
//! repository). A program that uses this crate has that library inside, so it is
//! one file to copy: it needs no other file, no rpath and no `LD_LIBRARY_PATH`.
//!
//! UNPROVEN. The functions that the library exports call proven Rattle crates,
//! but nothing here is proven: not this wrapper, not those exports, and not the
//! joined library, which has no verdict. See `docs/trust.md`.
//!
//! Do not call it from a signal handler: Rattle does not allow that. A call
//! costs about 15 ns before it does anything, so prefer a function that does
//! more at once, such as [`read_fields`].

#[cfg(not(ironwire_core_dynamic))]
mod embedded;
mod lifecycle;
mod raw;
mod routes;
mod write;

pub use lifecycle::{Action, Event, Lifecycle, Phase};
pub use routes::{Dispatch, RouteTable, check_value, param, query_value};
pub use write::{push_content_length, push_field, push_status};

use raw::{RawAnswer, RawHead};
use std::fmt;
use std::sync::OnceLock;

/// The text of `ffi/src/lib.rt` that this crate was built with, which the
/// library has to have been built with too.
const INTERFACE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/interface.rt"));

/// The library was built from another `ffi/src/lib.rt` than this crate.
///
/// A struct or an answer's numbers may then mean something else on each side,
/// which would give wrong answers with no error, so no function here calls
/// such a library: each panics with this error instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mismatch;

impl fmt::Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "libironwire_core.so was built from another version of ffi/src/lib.rt than this program: \
             run scripts/build-core.sh, then build the program again",
        )
    }
}

impl std::error::Error for Mismatch {}

/// Whether the library was built from the same `ffi/src/lib.rt` as this
/// crate, byte for byte. It asks the library once, the first time.
///
/// Every other function here checks it first, and panics on a mismatch. A
/// program can call this when it starts, to stop with an error instead.
///
/// # Panics
///
/// If the library, which is inside the program, cannot be loaded: that needs
/// `memfd_create` and `/proc`. So does every other function here.
pub fn check_library() -> Result<(), Mismatch> {
    static SAME: OnceLock<bool> = OnceLock::new();
    let same = *SAME.get_or_init(|| {
        let mut text = vec![0; INTERFACE.len()];
        // SAFETY: a live slice, which is only written to.
        let len = unsafe { raw::ironwire_interface(text.as_mut_ptr(), text.len()) };
        len == INTERFACE.len() && text == INTERFACE
    });
    if same { Ok(()) } else { Err(Mismatch) }
}

/// Panics unless the library and this crate come from the same `ffi/`.
#[inline]
fn checked() {
    if check_library().is_err() {
        mismatch();
    }
}

#[cold]
fn mismatch() -> ! {
    panic!("{}", Mismatch)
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
/// If the library was built from another `ffi/src/lib.rt` (see
/// [`check_library`]), or if its answer is not one that the parser can give.
#[inline]
pub fn parse_head(buf: &[u8]) -> Head {
    crate::checked();
    // SAFETY: the pointer and length are a live slice's, the function only
    // reads those bytes and keeps no pointer, and the struct is the same on
    // both sides. It may be called on any thread.
    let raw = unsafe { raw::ironwire_parse_head(buf.as_ptr(), buf.len()) };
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

/// The answer of a function is not one that it can give.
#[cold]
fn impossible(function: &str, answer: &RawAnswer) -> ! {
    panic!("libironwire_core.so gave an impossible answer to {function}: {answer:?}")
}

/// `buf[start..start + len]`, which the proofs say is inside `buf`.
#[inline]
fn part(buf: &[u8], start: usize, len: usize) -> &[u8] {
    &buf[start..][..len]
}

/// How many bytes of a target come before its `?`, or all of them.
#[inline]
pub fn path_len(target: &[u8]) -> usize {
    crate::checked();
    // SAFETY: a live slice that is only read.
    unsafe { raw::ironwire_path_len(target.as_ptr(), target.len()) }
}

/// Where a header field is in the buffer that it was read from. The default
/// is an empty field at the start.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FieldAt {
    name_start: usize,
    name_len: usize,
    value_start: usize,
    value_len: usize,
}

impl FieldAt {
    /// Its name in `buf`, the buffer that it was read from.
    #[inline]
    pub fn name<'a>(&self, buf: &'a [u8]) -> &'a [u8] {
        part(buf, self.name_start, self.name_len)
    }

    /// Its value in `buf`, without the white space around it.
    #[inline]
    pub fn value<'a>(&self, buf: &'a [u8]) -> &'a [u8] {
        part(buf, self.value_start, self.value_len)
    }
}

/// What the start of a buffer says about one field line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    /// The field, and the length of its line with the CRLF.
    Complete(FieldAt, usize),
    Partial,
    BadName,
    BadValue,
}

/// Reads one field line at the start of `buf`.
pub fn parse_field(buf: &[u8]) -> Field {
    let mut at = FieldAt::default();
    crate::checked();
    // SAFETY: a live slice that is only read, and a live struct that has the
    // same layout on both sides.
    let answer = unsafe { raw::ironwire_parse_field(buf.as_ptr(), buf.len(), &mut at) };
    match answer.status {
        0 => Field::Complete(at, answer.c),
        1 => Field::Partial,
        2 => Field::BadName,
        3 => Field::BadValue,
        _ => impossible("parse_field", &answer),
    }
}

/// Reads field lines from the start of `block` into `out`, until `out` is full
/// or a line is not a whole, valid field. Returns how many it read. With the
/// block of a complete head, `out[..field_count]` is all its fields.
#[inline]
pub fn read_fields(block: &[u8], out: &mut [FieldAt]) -> usize {
    crate::checked();
    // SAFETY: a live slice that is only read, and one of structs that have the
    // same layout on both sides.
    unsafe { raw::ironwire_parse_fields(block.as_ptr(), block.len(), out.as_mut_ptr(), out.len()) }
}

/// How the body of a request is framed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Framing {
    NoBody,
    /// One `Content-Length`: the body has this many bytes.
    Sized(usize),
    /// One `Transfer-Encoding: chunked`.
    Chunked,
    /// Two framing fields, a bad length, or a coding other than `chunked`.
    Invalid,
}

/// How the body is framed, from the header block of a complete head and its
/// number of fields. `Chunked` in an HTTP/1.0 request is for the caller to
/// refuse.
#[inline]
pub fn framing(block: &[u8], field_count: usize) -> Framing {
    crate::checked();
    // SAFETY: a live slice that is only read.
    let answer = unsafe { raw::ironwire_framing(block.as_ptr(), block.len(), field_count) };
    match answer.status {
        0 => Framing::NoBody,
        1 => Framing::Sized(answer.a),
        2 => Framing::Chunked,
        3 => Framing::Invalid,
        _ => impossible("framing", &answer),
    }
}

/// What the start of a buffer says about a chunk's size line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChunkSize {
    Complete {
        /// How many bytes of data the chunk has. It can be any `usize`.
        size: usize,
        /// The length of the size line with its CRLF.
        line: usize,
    },
    Partial,
    Invalid,
}

/// Reads a chunk's size line at the start of `buf`.
#[inline]
pub fn chunk_size(buf: &[u8]) -> ChunkSize {
    crate::checked();
    // SAFETY: a live slice that is only read.
    let answer = unsafe { raw::ironwire_chunk_size(buf.as_ptr(), buf.len()) };
    match answer.status {
        0 => ChunkSize::Complete { size: answer.a, line: answer.b },
        1 => ChunkSize::Partial,
        2 => ChunkSize::Invalid,
        _ => impossible("chunk_size", &answer),
    }
}

/// Whether the connection stays open after a request with this version and
/// header block, by RFC 9112, section 9.3.
#[inline]
pub fn persistent(version: Version, block: &[u8], field_count: usize) -> bool {
    let version = match version {
        Version::Http10 => 10,
        Version::Http11 => 11,
    };
    crate::checked();
    // SAFETY: a live slice that is only read.
    unsafe { raw::ironwire_persistent(version, block.as_ptr(), block.len(), field_count) }
}
