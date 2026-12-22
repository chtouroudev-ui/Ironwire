//! Measures a server's speed for `GET /`, with keep-alive or with a new
//! connection for each request. Unproven test code.
//!
//! Usage:
//!   connbench ADDRESS keepalive CONNECTIONS REQUESTS
//!   connbench ADDRESS fresh CONNECTIONS REQUESTS
//! REQUESTS is the total, split between CONNECTIONS client threads that
//! each keep one request in flight. It prints requests per second and the
//! latency percentiles, and exits with status 1 if an answer was not 200.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Instant;

const REQUEST: &[u8] = b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n";

/// Reads one answer: its head, then Content-Length bytes. Returns whether
/// its status was 200, and whether the server will close the connection.
/// `pending` keeps what was read past its end.
fn read_answer(stream: &mut TcpStream, pending: &mut Vec<u8>) -> Option<(bool, bool)> {
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(end) = pending.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&pending[..end]).to_ascii_lowercase();
            let size = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while pending.len() < end + 4 + size {
                let n = stream.read(&mut chunk).ok()?;
                if n == 0 {
                    return None;
                }
                pending.extend_from_slice(&chunk[..n]);
            }
            let ok = head.starts_with("http/1.1 200");
            let closing = head.lines().any(|l| l.starts_with("connection:") && l.contains("close"));
            pending.drain(..end + 4 + size);
            return Some((ok, closing));
        }
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        pending.extend_from_slice(&chunk[..n]);
    }
}

fn client(address: &str, fresh: bool, count: usize) -> (Vec<u64>, usize) {
    let mut times = Vec::with_capacity(count);
    let mut bad = 0;
    let mut kept: Option<TcpStream> = None;
    let mut pending = Vec::new();
    for _ in 0..count {
        let start = Instant::now();
        let mut stream = match kept.take() {
            Some(s) => s,
            None => {
                pending.clear();
                let s = TcpStream::connect(address).expect("connect");
                s.set_nodelay(true).ok();
                s
            }
        };
        let answer = if stream.write_all(REQUEST).is_ok() { read_answer(&mut stream, &mut pending) } else { None };
        times.push(start.elapsed().as_nanos() as u64);
        match answer {
            Some((true, closing)) => {
                if !fresh && !closing {
                    kept = Some(stream);
                }
            }
            _ => bad += 1,
        }
    }
    (times, bad)
}

fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    let address = arguments[1].clone();
    let fresh = arguments[2] == "fresh";
    let connections: usize = arguments[3].parse().unwrap();
    let total: usize = arguments[4].parse().unwrap();
    let each = total / connections;
    let start = Instant::now();
    let workers: Vec<_> = (0..connections)
        .map(|_| {
            let address = address.clone();
            std::thread::spawn(move || client(&address, fresh, each))
        })
        .collect();
    let mut times = Vec::new();
    let mut bad = 0;
    for w in workers {
        let (t, b) = w.join().unwrap();
        times.extend(t);
        bad += b;
    }
    let seconds = start.elapsed().as_secs_f64();
    times.sort_unstable();
    let at = |p: f64| times[((times.len() as f64 * p) as usize).min(times.len() - 1)] as f64 / 1000.0;
    println!(
        "mode {} connections {} requests {} bad {} req/s {:.0} p50 {:.1} us p99 {:.1} us",
        if fresh { "fresh" } else { "keepalive" },
        connections,
        times.len(),
        bad,
        times.len() as f64 / seconds,
        at(0.50),
        at(0.99)
    );
    if bad > 0 {
        std::process::exit(1);
    }
}
