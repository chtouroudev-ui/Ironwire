#![no_main]
//! A connection of HTTP/1.1. The answers can be read by another parser, and do not depend on how the
//! bytes were cut on their way.

use ironwire_fuzz::{SERVER, cut, runtime, talk};
use libfuzzer_sys::fuzz_target;
use std::cell::LazyCell;

thread_local!(static RUNTIME: LazyCell<tokio::runtime::Runtime> = const { LazyCell::new(runtime) });

/// Without what differs between two times. Whether a client is told to go on depends on whether its
/// body is there already.
fn plain(bytes: &[u8]) -> Vec<Vec<u8>> {
    const GO_ON: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n";
    let mut rest = bytes;
    let mut all = Vec::new();
    while let Some(first) = rest.first() {
        match rest.strip_prefix(GO_ON) {
            Some(after) => rest = after,
            None => {
                all.push(*first);
                rest = &rest[1..];
            }
        }
    }
    let lines = all.split_inclusive(|it| *it == b'\n');
    lines.filter(|it| !it.starts_with(b"date: ") && !it.starts_with(b"x-request-id: ")).map(<[u8]>::to_vec).collect()
}

fuzz_target!(|input: (Vec<u8>, &[u8])| {
    let (mut cuts, bytes) = input;
    cuts.truncate(64);
    RUNTIME.with(|runtime| {
        runtime.block_on(async {
            let whole = talk(async |io| SERVER.connection(io, None).await, &[bytes]).await;
            let pieces = cut(bytes, &cuts);
            let parts = talk(async |io| SERVER.connection(io, None).await, &pieces).await;
            let (whole, parts) = (plain(&whole), plain(&parts));
            assert!(whole == parts, "{:?}\nand in pieces\n{:?}", text(&whole), text(&parts));
            if let Some(first) = whole.first() {
                let mut fields = [httparse::EMPTY_HEADER; 64];
                let all = whole.concat();
                let head = httparse::Response::new(&mut fields).parse(&all).map(|it| it.is_complete());
                assert_eq!(head, Ok(true), "{:?}", String::from_utf8_lossy(first));
            }
        });
    });
});

fn text(lines: &[Vec<u8>]) -> String {
    String::from_utf8_lossy(&lines.concat()).into_owned()
}
