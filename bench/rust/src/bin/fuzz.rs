//! A mutation fuzzer for the experimental server (`server/`), run against a
//! live server. Unproven test code.
//!
//!   fuzz ADDRESS CASES THREADS [SEED]
//!
//! Each case starts from a valid request (or two, pipelined), applies one to
//! four random mutations (flip, insert, delete, duplicate or swap bytes,
//! insert CR, LF, NUL, a space or a field such as `Transfer-Encoding`, cut
//! the end), sends it on a new connection in one to three writes, closes the
//! writing side and reads until the server closes. It checks that:
//!
//! - the server closes within 3 s (no hang);
//! - what it sent is a sequence of whole responses, each a status line
//!   `HTTP/1.1 NNN`, fields, `Content-Length`, and exactly that many bytes
//!   of body, with nothing after the last one (no broken framing);
//! - every status is one the server can give;
//! - the server still answers `GET /health` after every 1000 cases.
//!
//! It also compares the first request's head with httparse: a head that the
//! server accepted (any status but 400, 413, 414 and 505) and that httparse refuses is
//! printed, since Ironwire is meant to be the stricter of the two. Exits with
//! status 1 if a check failed.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SEEDS: &[&[u8]] = &[
    b"GET / HTTP/1.1\r\nHost: a\r\n\r\n",
    b"GET /health HTTP/1.1\r\nHost: example.com\r\nUser-Agent: fuzz/1\r\nAccept: */*\r\n\r\n",
    b"GET /users/42 HTTP/1.1\r\nHost: a\r\nConnection: keep-alive\r\n\r\n",
    b"GET /search?q=caf%C3%A9 HTTP/1.1\r\nHost: a\r\n\r\n",
    b"POST /echo HTTP/1.1\r\nHost: a\r\nContent-Type: text/plain\r\nContent-Length: 5\r\n\r\nhello",
    b"POST /echo HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
    b"GET /health HTTP/1.0\r\n\r\n",
    b"GET /health HTTP/1.1\r\nHost: a\r\n\r\nGET /users/7 HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n",
    b"POST /echo HTTP/1.1\r\nHost: a\r\nContent-Length: 3\r\n\r\nabcGET / HTTP/1.1\r\nHost: a\r\n\r\n",
];

const PIECES: &[&[u8]] = &[
    b"\r", b"\n", b"\r\n", b"\0", b" ", b"\t", b":", b"/", b"..", b"%", b"?", b"#",
    b"\r\nTransfer-Encoding: chunked", b"\r\nContent-Length: 0", b"\r\nContent-Length: 99999999999999999999",
    b"\r\nContent-Length: -1", b"\r\nContent-Length: 1, 2", b"\r\nTransfer-Encoding: gzip, chunked",
    b"\r\nHost: b", b"\r\n Folded: x", b"\r\nX: \x80\xff", b"HTTP/1.1", b"HTTP/2.0", b"\r\n\r\n",
    b"ffffffffffffffff", b"0\r\n\r\n", b";ext=1",
];

/// The statuses the server can give.
const STATUSES: &[u16] = &[200, 400, 404, 405, 413, 414, 500, 501, 503, 505];

fn next(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

fn below(seed: &mut u64, n: usize) -> usize {
    (next(seed) % n as u64) as usize
}

fn mutate(seed: &mut u64, base: &[u8]) -> Vec<u8> {
    let mut v = base.to_vec();
    for _ in 0..1 + below(seed, 4) {
        let at = if v.is_empty() { 0 } else { below(seed, v.len() + 1) };
        match below(seed, 7) {
            0 if !v.is_empty() => {
                let i = at.min(v.len() - 1);
                v[i] ^= 1 << below(seed, 8);
            }
            1 => v.insert(at, next(seed) as u8),
            2 if at < v.len() => {
                v.remove(at);
            }
            3 if at < v.len() => {
                let end = (at + 1 + below(seed, 16)).min(v.len());
                let piece = v[at..end].to_vec();
                let to = below(seed, v.len() + 1);
                v.splice(to..to, piece);
            }
            4 => {
                let piece = PIECES[below(seed, PIECES.len())];
                v.splice(at..at, piece.iter().copied());
            }
            5 if v.len() > 1 => {
                let j = below(seed, v.len());
                let i = at.min(v.len() - 1);
                v.swap(i, j);
            }
            _ => v.truncate(at), // catch-all: cut the end
        }
    }
    v
}

/// Checks that `out` is a sequence of whole responses; gives their statuses.
fn responses(out: &[u8]) -> Result<Vec<u16>, String> {
    let mut statuses = Vec::new();
    let mut pos = 0;
    while pos < out.len() {
        let rest = &out[pos..];
        let end = match rest.windows(4).position(|w| w == b"\r\n\r\n") {
            Some(e) => e,
            None => return Err(format!("a response head without its end at byte {pos}")),
        };
        let head = &rest[..end];
        if head.len() < 12 || &head[..9] != b"HTTP/1.1 " || head[12] != b' ' {
            return Err(format!("a bad status line at byte {pos}"));
        }
        let status = std::str::from_utf8(&head[9..12])
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or(format!("a bad status at byte {pos}"))?;
        if !STATUSES.contains(&status) {
            return Err(format!("status {status}, which the server never gives"));
        }
        let mut length = None;
        // The lines after the status line; the last one has no CR LF of
        // its own (it is part of the end of the head).
        let mut lines = Vec::new();
        let mut from = 0;
        for k in 0..head.len() {
            if head[k] == b'\n' {
                if k == 0 || head[k - 1] != b'\r' {
                    return Err(format!("a LF without CR in a response head at byte {pos}"));
                }
                lines.push(&head[from..k - 1]);
                from = k + 1;
            } else if head[k] == b'\r' && (k + 1 == head.len() || head[k + 1] != b'\n') {
                return Err(format!("a CR without LF in a response head at byte {pos}"));
            }
        }
        lines.push(&head[from..]);
        for line in lines.into_iter().skip(1) {
            let colon = line.iter().position(|&b| b == b':').ok_or("a field line without a colon")?;
            if line[..colon].eq_ignore_ascii_case(b"content-length") {
                if length.is_some() {
                    return Err("two Content-Length fields".into());
                }
                let n = std::str::from_utf8(&line[colon + 1..])
                    .ok()
                    .and_then(|s| s.trim().parse::<usize>().ok())
                    .ok_or("a bad Content-Length")?;
                length = Some(n);
            }
        }
        let n = length.ok_or("a response without Content-Length")?;
        let body_end = end + 4 + n;
        if body_end > rest.len() {
            return Err(format!("a body shorter than its Content-Length at byte {pos}"));
        }
        statuses.push(status);
        pos += body_end;
    }
    Ok(statuses)
}

fn send(address: &str, input: &[u8], splits: &[usize]) -> Result<Vec<u8>, String> {
    let mut s = TcpStream::connect(address).map_err(|e| format!("connect: {e}"))?;
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut from = 0;
    for &to in splits.iter().chain(std::iter::once(&input.len())) {
        if s.write_all(&input[from..to]).is_err() {
            break; // the server may close before reading everything
        }
        from = to;
    }
    let _ = s.shutdown(Shutdown::Write);
    let mut out = Vec::new();
    let mut buf = [0u8; 65536];
    loop {
        match s.read(&mut buf) {
            Ok(0) => return Ok(out),
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => return Ok(out),
            Err(e) => return Err(format!("no close within 3 s ({e})")),
        }
    }
}

fn health(address: &str) -> bool {
    match send(address, b"GET /health HTTP/1.1\r\nHost: a\r\n\r\n", &[]) {
        Ok(out) => out.starts_with(b"HTTP/1.1 200 ") && out.ends_with(b"ok\n"),
        Err(_) => false,
    }
}

fn shown(input: &[u8]) -> String {
    input.escape_ascii().to_string()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let address = args[1].clone();
    let cases: usize = args[2].parse().unwrap();
    let threads: usize = args[3].parse().unwrap();
    let seed0: u64 = args.get(4).map(|s| s.parse().unwrap()).unwrap_or(0x9e3779b97f4a7c15);

    let done = Arc::new(AtomicUsize::new(0));
    let failures = Arc::new(Mutex::new(Vec::<String>::new()));
    let stricter = Arc::new(AtomicUsize::new(0));
    let looser = Arc::new(Mutex::new(Vec::<String>::new()));
    let counts = Arc::new(Mutex::new([0usize; 4])); // accepted, refused, closed silently, pipelined
    let start = Instant::now();

    let mut handles = Vec::new();
    for t in 0..threads {
        let (address, done, failures, stricter, looser, counts) =
            (address.clone(), done.clone(), failures.clone(), stricter.clone(), looser.clone(), counts.clone());
        handles.push(std::thread::spawn(move || {
            let mut seed = seed0 ^ ((t as u64 + 1) * 0x2545f4914f6cdd1d);
            loop {
                let i = done.fetch_add(1, Ordering::Relaxed);
                if i >= cases {
                    return;
                }
                let base = SEEDS[below(&mut seed, SEEDS.len())];
                let input = mutate(&mut seed, base);
                let mut splits: Vec<usize> = (0..below(&mut seed, 3)).map(|_| below(&mut seed, input.len() + 1)).collect();
                splits.sort();
                let fail = |why: String| failures.lock().unwrap().push(format!("case {i}: {why}: {}", shown(&input)));
                match send(&address, &input, &splits) {
                    Err(e) => fail(e),
                    Ok(out) => match responses(&out) {
                        Err(e) => fail(format!("{e}; answer: {}", shown(&out))),
                        Ok(st) => {
                            let mut c = counts.lock().unwrap();
                            match st.first() {
                                None => c[2] += 1,
                                Some(400) | Some(413) | Some(414) | Some(505) => c[1] += 1,
                                Some(_) => c[0] += 1,
                            }
                            if st.len() > 1 {
                                c[3] += 1;
                            }
                            drop(c);
                            let mut fields = [httparse::EMPTY_HEADER; 64];
                            let mut req = httparse::Request::new(&mut fields);
                            let theirs = req.parse(&input);
                            match (st.first(), theirs) {
                                (Some(s), Err(e)) if *s != 400 && *s != 413 && *s != 414 && *s != 505 => {
                                    looser.lock().unwrap().push(format!("status {s}, httparse {e:?}: {}", shown(&input)))
                                }
                                (Some(400), Ok(httparse::Status::Complete(_))) => {
                                    stricter.fetch_add(1, Ordering::Relaxed);
                                }
                                _ => {} // catch-all: both agree, or the head is cut
                            }
                        }
                    },
                }
                if i % 1000 == 999 && !health(&address) {
                    fail("GET /health failed after this case".into());
                }
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let alive = health(&address);
    let c = *counts.lock().unwrap();
    let failures = failures.lock().unwrap();
    let looser = looser.lock().unwrap();
    println!(
        "fuzz: {cases} cases on {threads} threads in {:.1} s: {} accepted, {} refused (400, 413, 414, 505), {} closed without an answer, {} with pipelined answers",
        start.elapsed().as_secs_f64(), c[0], c[1], c[2], c[3]
    );
    println!(
        "httparse: {} heads it accepts that the server refuses; {} heads the server accepts that httparse refuses",
        stricter.load(Ordering::Relaxed),
        looser.len()
    );
    for l in looser.iter().take(20) {
        println!("  looser: {l}");
    }
    println!("failures: {}; server alive at the end: {alive}", failures.len());
    for f in failures.iter().take(20) {
        println!("  {f}");
    }
    if !failures.is_empty() || !alive {
        std::process::exit(1);
    }
}
