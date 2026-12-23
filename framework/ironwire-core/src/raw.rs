//! The C interface of `ffi/src/lib.rt`, which says what each function does.
//! Change both together.
//!
//! A slice is a pointer and a length here, as Rattle passes its `&[T]`.

use crate::FieldAt;

#[repr(C)]
pub struct RawHead {
    pub status: u32,
    pub error: u32,
    pub method_len: usize,
    pub target_len: usize,
    pub version: usize,
    pub field_count: usize,
    pub end: usize,
}

#[repr(C)]
#[derive(Debug)]
pub struct RawAnswer {
    pub status: usize,
    pub a: usize,
    pub b: usize,
    pub c: usize,
}

type Bytes = *const u8;

// They may be called on any thread, but not from a signal handler. Each only
// touches the slices that it gets, and only during the call.
unsafe extern "C" {
    /// Writes the text of `ffi/src/lib.rt` to `out` if it has room for all of
    /// it, and returns its length.
    pub fn ironwire_interface(out: *mut u8, room: usize) -> usize;
    pub fn ironwire_parse_head(buf: Bytes, len: usize) -> RawHead;
    pub fn ironwire_path_len(target: Bytes, len: usize) -> usize;
    pub fn ironwire_parse_field(buf: Bytes, len: usize, out: *mut FieldAt) -> RawAnswer;
    pub fn ironwire_parse_fields(block: Bytes, len: usize, out: *mut FieldAt, room: usize) -> usize;
    pub fn ironwire_framing(block: Bytes, len: usize, count: usize) -> RawAnswer;
    pub fn ironwire_chunk_size(buf: Bytes, len: usize) -> RawAnswer;
    pub fn ironwire_persistent(version: usize, block: Bytes, len: usize, count: usize) -> bool;
    pub fn ironwire_compile(table: Bytes, len: usize, out: *mut usize, room: usize) -> usize;
    /// `index` has to be what `ironwire_compile` gave for this table: the
    /// proof of `dispatch_indexed` requires it.
    pub fn ironwire_dispatch(
        table: Bytes,
        table_len: usize,
        index: *const usize,
        index_len: usize,
        method: Bytes,
        method_len: usize,
        path: Bytes,
        path_len: usize,
    ) -> RawAnswer;
    pub fn ironwire_param(pattern: Bytes, pattern_len: usize, path: Bytes, path_len: usize, k: usize) -> RawAnswer;
    pub fn ironwire_query_value(query: Bytes, query_len: usize, key: Bytes, key_len: usize) -> RawAnswer;
    pub fn ironwire_check_value(buf: Bytes, len: usize, slash: bool) -> RawAnswer;
    pub fn ironwire_lifecycle(phase: usize, count: usize, event: usize, flag: bool) -> RawAnswer;
    pub fn ironwire_push_status(out: *mut u8, room: usize, code: u16, reason: Bytes, len: usize) -> RawAnswer;
    pub fn ironwire_push_field(
        out: *mut u8,
        room: usize,
        name: Bytes,
        name_len: usize,
        value: Bytes,
        value_len: usize,
    ) -> RawAnswer;
    pub fn ironwire_push_content_length(out: *mut u8, room: usize, n: usize) -> RawAnswer;
}
