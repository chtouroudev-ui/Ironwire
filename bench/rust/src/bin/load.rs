//! A load generator for the experimental server (server/), to check that it
//! stays up and answers right under local load. Unproven test code.
//!
//! Usage:
//!   load ADDRESS normal CONNECTIONS REQUESTS   keep-alive clients, one request
//!                                              in flight each, checked answers
//!   load ADDRESS abuse CONNECTIONS ROUNDS      clients that send garbage,
//!                                              cut requests and smuggling
//!                                              attempts, then hang up
//! It prints a summary, then asks for /health. It exits with status 1 if an
//! answer was wrong or /health did not answer 200.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::{Duration, Instant};

/// A request and the status its answer must have.
fn request(k: usize, i: usize) -> (Vec<u8>, &'static str) {
    match i % 6 {
        0 => (b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n".to_vec(), "200"),
        1 => (format!("GET /users/{} HTTP/1.1\r\nHost: localhost\r\n\r\n", k * 1000 + i).into_bytes(), "200"),
        2 => {
            let body = "x".repeat(64);
            let text = format!("POST /echo HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}", body.len(), body);
            (text.into_bytes(), "200")
        }
        3 => (
            b"POST /echo HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n".to_vec(),
            "200",
        ),
        4 => (b"GET /search?q=caf%C3%A9&page=2 HTTP/1.1\r\nHost: localhost\r\n\r\n".to_vec(), "200"),
        _ => (b"GET /nothing/here HTTP/1.1\r\nHost: localhost\r\n\r\n".to_vec(), "404"),
    }
}

/// Reads one response; returns its status code, or None if the connection
/// broke or the response was malformed.
fn read_response(stream: &mut TcpStream, pending: &mut Vec<u8>) -> Option<String> {
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(end) = pending.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = std::str::from_utf8(&pending[..end]).ok()?.to_string();
            let status = head.split(' ').nth(1)?.to_string();
            let length: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("Content-Length: "))
                .and_then(|v| v.trim().parse().ok())?;
            while pending.len() < end + 4 + length {
                let n = stream.read(&mut chunk).ok()?;
                if n == 0 {
                    return None;
                }
                pending.extend_from_slice(&chunk[..n]);
            }
            pending.drain(..end + 4 + length);
            return Some(status);
        }
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        pending.extend_from_slice(&chunk[..n]);
    }
}

fn normal(address: &str, connections: usize, requests: usize) -> bool {
    let start = Instant::now();
    let workers: Vec<_> = (0..connections)
        .map(|k| {
            let address = address.to_string();
            std::thread::spawn(move || {
                let mut latencies = Vec::with_capacity(requests);
                let mut wrong = 0usize;
                let Ok(mut stream) = TcpStream::connect(&address) else { return (latencies, requests) };
                stream.set_nodelay(true).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                let mut pending = Vec::new();
                for i in 0..requests {
                    let (bytes, expected) = request(k, i);
                    let sent = Instant::now();
                    let mut status = None;
                    // The server closes a connection after 1000 requests
                    // (crates/lifecycle), as a client expects: then
                    // connect again, once, and send the request again.
                    for attempt in 0..2 {
                        if attempt == 1 {
                            let Ok(s) = TcpStream::connect(&address) else { break };
                            stream = s;
                            stream.set_nodelay(true).unwrap();
                            stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                            pending.clear();
                        }
                        if stream.write_all(&bytes).is_err() {
                            continue;
                        }
                        status = read_response(&mut stream, &mut pending);
                        if status.is_some() {
                            break;
                        }
                    }
                    match status {
                        Some(status) if status == expected => latencies.push(sent.elapsed().as_nanos() as u64),
                        Some(_) => wrong += 1,
                        None => {
                            wrong += requests - i;
                            break;
                        }
                    }
                }
                (latencies, wrong)
            })
        })
        .collect();
    let mut latencies = Vec::new();
    let mut wrong = 0;
    for worker in workers {
        let (l, w) = worker.join().unwrap();
        latencies.extend(l);
        wrong += w;
    }
    let elapsed = start.elapsed().as_secs_f64();
    latencies.sort_unstable();
    let at = |q: f64| {
        let i = ((latencies.len() as f64 * q) as usize).min(latencies.len().saturating_sub(1));
        latencies.get(i).copied().unwrap_or(0) as f64 / 1000.0
    };
    println!(
        "normal: {} connections x {} requests: {} answered right, {} wrong, {:.1} s, {:.0} requests/s, \
         latency p50 {:.1} us, p99 {:.1} us, max {:.1} us",
        connections,
        requests,
        latencies.len(),
        wrong,
        elapsed,
        latencies.len() as f64 / elapsed,
        at(0.5),
        at(0.99),
        at(1.0)
    );
    wrong == 0
}

/// A small fixed-seed generator, so that runs repeat.
fn next(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

fn abuse(address: &str, connections: usize, rounds: usize) {
    let start = Instant::now();
    let workers: Vec<_> = (0..connections)
        .map(|k| {
            let address = address.to_string();
            std::thread::spawn(move || {
                let mut seed = 0x9E37_79B9_7F4A_7C15u64 ^ (k as u64 + 1);
                // 400, 413, closed without an answer, anything else
                let mut counts = [0usize; 4];
                for _ in 0..rounds {
                    let Ok(mut stream) = TcpStream::connect(&address) else { continue };
                    stream.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
                    let bytes: Vec<u8> = match next(&mut seed) % 5 {
                        0 => {
                            let n = next(&mut seed) % 2000;
                            (0..n).map(|_| next(&mut seed) as u8).collect()
                        }
                        1 => b"POST /echo HTTP/1.1\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".to_vec(),
                        // A bare LF in a chunk extension, a known way to smuggle.
                        2 => b"POST /echo HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n5;x\nhello\r\n0\r\n\r\n".to_vec(),
                        3 => {
                            let mut v = b"GET / HTTP/1.1\r\nX-Big: ".to_vec();
                            v.extend(std::iter::repeat(b'a').take(70000));
                            v
                        }
                        _ => b"GET /users/42 HTTP/1.1\r\nHost: localhost\r\nContent-Le".to_vec(),
                    };
                    let _ = stream.write_all(&bytes);
                    let _ = stream.shutdown(Shutdown::Write);
                    let mut answer = Vec::new();
                    let _ = stream.read_to_end(&mut answer);
                    if answer.starts_with(b"HTTP/1.1 400") {
                        counts[0] += 1;
                    } else if answer.starts_with(b"HTTP/1.1 413") {
                        counts[1] += 1;
                    } else if answer.is_empty() {
                        counts[2] += 1;
                    } else {
                        counts[3] += 1;
                    }
                }
                counts
            })
        })
        .collect();
    let mut total = [0usize; 4];
    for worker in workers {
        let counts = worker.join().unwrap();
        for i in 0..4 {
            total[i] += counts[i];
        }
    }
    println!(
        "abuse: {} connections x {} rounds in {:.1} s: {} answered 400, {} answered 413, \
         {} closed without an answer, {} other",
        connections,
        rounds,
        start.elapsed().as_secs_f64(),
        total[0],
        total[1],
        total[2],
        total[3]
    );
}

fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    let address = &arguments[1];
    let connections: usize = arguments[3].parse().unwrap();
    let count: usize = arguments[4].parse().unwrap();
    let ok = match arguments[2].as_str() {
        "abuse" => {
            abuse(address, connections, count);
            true
        }
        _ => normal(address, connections, count),
    };
    let health = TcpStream::connect(address).ok().and_then(|mut s| {
        s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        s.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n").ok()?;
        let mut pending = Vec::new();
        read_response(&mut s, &mut pending)
    });
    let healthy = health.as_deref() == Some("200");
    println!("health after: {}", health.unwrap_or_else(|| "no answer".to_string()));
    if !ok || !healthy {
        std::process::exit(1);
    }
}
