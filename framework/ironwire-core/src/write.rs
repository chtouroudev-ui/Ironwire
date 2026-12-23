//! Writing the head of a response.

use crate::impossible;
use crate::raw::{self, RawAnswer};

/// Appends to `out` the at most `most` bytes that `write` gives.
fn append(out: &mut Vec<u8>, most: usize, name: &str, write: impl FnOnce(&mut [u8]) -> RawAnswer) -> bool {
    let start = out.len();
    out.resize(start + most, 0);
    let answer = write(&mut out[start..]);
    let count = match answer.status {
        0 if answer.a <= most => answer.a,
        1 => 0,
        _ => impossible(name, &answer),
    };
    out.truncate(start + count);
    answer.status == 0
}

/// Appends the status line. It appends nothing and returns false unless the
/// code is from 100 to 599 and the reason holds only bytes that a field's
/// value may hold.
pub fn push_status(out: &mut Vec<u8>, code: u16, reason: &[u8]) -> bool {
    // `HTTP/1.1 200 `, the reason and CRLF.
    append(out, reason.len() + 15, "push_status", |room| {
        crate::checked();
        // SAFETY: both are live slices, and only `room` is written to.
        unsafe { raw::ironwire_push_status(room.as_mut_ptr(), room.len(), code, reason.as_ptr(), reason.len()) }
    })
}

/// Appends the line `name: value`. It appends nothing and returns false if
/// they could make a client read another field or another value.
pub fn push_field(out: &mut Vec<u8>, name: &[u8], value: &[u8]) -> bool {
    append(out, name.len() + value.len() + 4, "push_field", |room| {
        crate::checked();
        // SAFETY: all are live slices, and only `room` is written to.
        unsafe {
            raw::ironwire_push_field(
                room.as_mut_ptr(),
                room.len(),
                name.as_ptr(),
                name.len(),
                value.as_ptr(),
                value.len(),
            )
        }
    })
}

/// Appends the line `Content-Length: n`.
pub fn push_content_length(out: &mut Vec<u8>, n: usize) {
    // The name takes 16 bytes, a `usize` at most 20 digits, CRLF 2.
    append(out, 38, "push_content_length", |room| {
        crate::checked();
        // SAFETY: a live slice.
        unsafe { raw::ironwire_push_content_length(room.as_mut_ptr(), room.len(), n) }
    });
}
