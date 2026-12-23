#![no_main]
//! A connection of HTTP/2, after the encryption and the first words of the client. What comes back
//! are whole frames, and it ends.

use ironwire_fuzz::{SERVER, cut, runtime, talk};
use libfuzzer_sys::fuzz_target;
use std::cell::LazyCell;

thread_local!(static RUNTIME: LazyCell<tokio::runtime::Runtime> = const { LazyCell::new(runtime) });

const START: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0";

fuzz_target!(|input: (Vec<u8>, &[u8])| {
    let (mut cuts, bytes) = input;
    cuts.truncate(64);
    let mut pieces = vec![START];
    pieces.extend(cut(bytes, &cuts));
    RUNTIME.with(|runtime| {
        let answer = runtime.block_on(talk(async |io| SERVER.http2_connection(io).await, &pieces));
        let mut rest = &answer[..];
        while !rest.is_empty() {
            assert!(rest.len() >= 9, "a frame that ends in its head");
            let long = u32::from_be_bytes([0, rest[0], rest[1], rest[2]]) as usize;
            assert!(long <= 16_384 && rest.len() >= 9 + long, "a frame of {long}, and {} are there", rest.len() - 9);
            rest = &rest[9 + long..];
        }
    });
});
