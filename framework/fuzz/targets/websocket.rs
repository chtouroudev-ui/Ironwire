#![no_main]
//! What a client sends once it speaks WebSocket. The answers are whole frames, and do not depend on
//! how the bytes were cut.

use ironwire_fuzz::{SERVER, cut, runtime, talk};
use libfuzzer_sys::fuzz_target;
use std::cell::LazyCell;

thread_local!(static RUNTIME: LazyCell<tokio::runtime::Runtime> = const { LazyCell::new(runtime) });

const HEAD: &[u8] = b"GET /ws HTTP/1.1\r\nHost: a\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n\
    Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n";

fn frames(answer: &[u8]) -> &[u8] {
    let end = answer.windows(4).position(|it| it == b"\r\n\r\n").expect("the head of the answer");
    assert!(answer.starts_with(b"HTTP/1.1 101 "));
    let frames = &answer[end + 4..];
    let mut rest = frames;
    let mut is_over = false;
    while let [first, second, more @ ..] = rest {
        assert!(!is_over, "nothing comes after the goodbye");
        assert!(matches!(first, 0x81 | 0x82 | 0x88 | 0x89 | 0x8a), "{first:x}");
        is_over = *first == 0x88;
        let (long, more) = match (second, more) {
            (126, [a, b, more @ ..]) => (usize::from(u16::from_be_bytes([*a, *b])), more),
            (0..126, more) => (usize::from(*second), more),
            _ => panic!("no answer here is as long as {second}"),
        };
        assert!(more.len() >= long, "a frame that is not whole");
        rest = &more[long..];
    }
    assert!(rest.is_empty());
    frames
}

fuzz_target!(|input: (Vec<u8>, &[u8])| {
    let (mut cuts, bytes) = input;
    cuts.truncate(64);
    RUNTIME.with(|runtime| {
        runtime.block_on(async {
            let whole = talk(async |io| SERVER.connection(io, None).await, &[HEAD, bytes]).await;
            let mut pieces = vec![HEAD];
            pieces.extend(cut(bytes, &cuts));
            let parts = talk(async |io| SERVER.connection(io, None).await, &pieces).await;
            assert_eq!(frames(&whole), frames(&parts));
        });
    });
});
