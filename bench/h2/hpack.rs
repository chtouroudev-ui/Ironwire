//! Times the HPACK decoder of `h2` and ours on the blocks that the encoder of `h2` writes, after it
//! has checked that both give the same fields. `run.sh` builds it inside a copy of `h2`.

use bytes::BytesMut;
use h2::hpack::{Decoder, Encoder, Header};
use h2::ours::hpackblock::{Block, decode_block};
use http::{HeaderName, HeaderValue, Method};
use std::hint::black_box;
use std::io::Cursor;
use std::ops::ControlFlow;
use std::time::Instant;
type H = Header<Option<HeaderName>>;
fn fields(path: &'static str, browser: bool) -> Vec<H> {
    let s = |x: &'static str| h2::hpack::BytesStr::try_from(bytes::Bytes::from_static(x.as_bytes())).unwrap();
    let mut v = vec![
        Header::Method(Method::GET),
        Header::Scheme(s("https")),
        Header::Authority(s("www.example.com")),
        Header::Path(s(path)),
    ];
    if browser {
        for (n, x) in [
            (
                "sec-ch-ua",
                "\"Chromium\";v=\"140\", \"Not=A?Brand\";v=\"24\", \"Google Chrome\";v=\"140\"",
            ),
            ("sec-ch-ua-mobile", "?0"),
            ("sec-ch-ua-platform", "\"Linux\""),
            ("upgrade-insecure-requests", "1"),
            (
                "user-agent",
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36",
            ),
            (
                "accept",
                "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8",
            ),
            ("sec-fetch-site", "none"),
            ("sec-fetch-mode", "navigate"),
            ("sec-fetch-user", "?1"),
            ("sec-fetch-dest", "document"),
            ("accept-encoding", "gzip, deflate, br, zstd"),
            ("accept-language", "fr-FR,fr;q=0.9,en-US;q=0.8,en;q=0.7"),
            ("cookie", "session=6b1f0c9d2e7a4f58a3c0d9e8b7f6a5c4; theme=dark"),
            ("priority", "u=0, i"),
        ] {
            v.push(Header::Field {
                name: Some(HeaderName::from_static(n)),
                value: HeaderValue::from_static(x),
            });
        }
    }
    v
}
/// Nanoseconds for each connection, the best of some tries.
fn time(mut f: impl FnMut()) -> f64 {
    let mut best = f64::MAX;
    for _ in 0..15 {
        let t = Instant::now();
        for _ in 0..400 {
            f()
        }
        best = best.min(t.elapsed().as_nanos() as f64 / 400.0);
    }
    best
}
fn main() {
    for browser in [false, true] {
        let mut enc = Encoder::new(4096, 0);
        let blocks: Vec<BytesMut> = ["/", "/", "/app/list?page=2"]
            .iter()
            .map(|p| {
                let mut b = BytesMut::new();
                enc.encode(fields(p, browser), &mut b);
                b
            })
            .collect();
        // Same answers.
        let (mut store, mut out) = (vec![0u8; 4096], vec![0u8; 16384]);
        let (mut u, mut l) = (0, 4096);
        let mut dec = Decoder::new(4096);
        for b in &blocks {
            let mut n = 0;
            let mut want = vec![];
            dec.decode(&mut Cursor::new(&mut b.clone()), |h| {
                n += 1;
                let (k, v) = match &h {
                    Header::Method(m) => (":method".to_string(), m.as_str().as_bytes().to_vec()),
                    Header::Scheme(x) => (":scheme".into(), x.as_bytes().to_vec()),
                    Header::Path(x) => (":path".into(), x.as_bytes().to_vec()),
                    Header::Authority(x) => (":authority".into(), x.as_bytes().to_vec()),
                    Header::Field { name, value } => (name.to_string(), value.as_bytes().to_vec()),
                    _ => panic!(),
                };
                want.extend([
                    (k.len() / 256) as u8,
                    k.len() as u8,
                    (v.len() / 256) as u8,
                    v.len() as u8,
                ]);
                want.extend(k.as_bytes());
                want.extend(v);
                ControlFlow::Continue(())
            })
            .ok()
            .unwrap();
            let Block::Complete(m, u2, l2) = decode_block(b, &mut store, u, l, 4096, &mut out) else {
                panic!()
            };
            assert!(out[..m] == want[..]);
            (u, l) = (u2, l2);
            println!(
                "browser={browser} block of {} bytes, {n} fields, {m} bytes out",
                b.len()
            );
        }
        // Connections of 1 block, and of 1 + 50 of the same one: the difference is a repeated block.
        let mut res = vec![];
        for more in [0usize, 50] {
            let h2 = time(|| {
                let mut d = Decoder::new(4096);
                for i in 0..=more {
                    let mut b = blocks[i.min(1)].clone();
                    d.decode(&mut Cursor::new(&mut b), |h| {
                        black_box(h);
                        ControlFlow::Continue(())
                    })
                    .ok()
                    .unwrap();
                }
            });
            let copy = time(|| {
                for i in 0..=more {
                    black_box(blocks[i.min(1)].clone());
                }
            });
            let us = time(|| {
                let (mut u, mut l) = (0, 4096);
                for i in 0..=more {
                    match decode_block(black_box(&blocks[i.min(1)]), &mut store, u, l, 4096, &mut out) {
                        Block::Complete(n, a, b) => {
                            black_box(n);
                            (u, l) = (a, b)
                        }
                        _ => panic!(),
                    }
                }
            });
            res.push((h2 - copy, us));
        }
        println!(
            "  first block: h2 {:.0} ns, ours {:.0} ns; repeated: h2 {:.0} ns, ours {:.0} ns",
            res[0].0,
            res[0].1,
            (res[1].0 - res[0].0) / 50.0,
            (res[1].1 - res[0].1) / 50.0
        );
    }
}
