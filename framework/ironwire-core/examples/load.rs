//! Load for examples/server.rs, with every answer checked. What to expect
//! comes from corpus/heads/expected.tsv, not from the library.
//!
//! Usage:
//!   load ADDRESS normal CONNECTIONS REQUESTS  keep-alive clients that send
//!                                 valid heads in groups of 1 to 16, some of
//!                                 them cut in two writes
//!   load ADDRESS abuse CONNECTIONS ROUNDS     one connection per round: invalid
//!                                 heads, random bytes, cut heads, heads sent
//!                                 byte by byte, and heads over the limits
//! It exits with status 1 if any answer was wrong or missing.

#[path = "../tests/common/mod.rs"]
mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct Case {
    bytes: Vec<u8>,
    answer: Vec<u8>,
}

fn response(status: &str, body: &str) -> Vec<u8> {
    format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
}

/// The valid heads, then the invalid ones.
fn cases() -> (Vec<Case>, Vec<Case>) {
    let (mut valid, mut invalid) = (Vec::new(), Vec::new());
    for mut file in common::files() {
        if let Some(numbers) = file.expected.strip_prefix("complete ") {
            let numbers: Vec<usize> = numbers.split(' ').map(|it| it.parse().unwrap()).collect();
            let [m, t, n, e] = numbers[..] else { panic!("{}", file.expected) };
            let line_end = file.bytes.windows(2).position(|it| it == b"\r\n").unwrap();
            let version = if file.bytes[..line_end].ends_with(b"HTTP/1.0") { "Http10" } else { "Http11" };
            file.bytes.truncate(e);
            let answer = response("200 OK", &format!("{m} {t} {version} {n} {e}"));
            valid.push(Case { bytes: file.bytes, answer });
        } else {
            let answer = response("400 Bad Request", &file.expected);
            invalid.push(Case { bytes: file.bytes, answer });
        }
    }
    (valid, invalid)
}

/// A small generator with a fixed seed, so that runs repeat.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }
}

/// How many of `requests` were answered right.
async fn normal(address: &str, seed: u64, requests: usize, valid: &[Case]) -> std::io::Result<usize> {
    let mut random = Random(seed);
    let mut stream = TcpStream::connect(address).await?;
    stream.set_nodelay(true)?;
    let (mut sent, mut wanted, mut got) = (Vec::new(), Vec::new(), Vec::new());
    let mut done = 0;
    while done < requests {
        let group = (1 + random.below(16)).min(requests - done);
        sent.clear();
        wanted.clear();
        for _ in 0..group {
            let case = &valid[random.below(valid.len())];
            sent.extend_from_slice(&case.bytes);
            wanted.extend_from_slice(&case.answer);
        }
        if random.below(8) == 0 {
            let cut = random.below(sent.len());
            stream.write_all(&sent[..cut]).await?;
            tokio::task::yield_now().await;
            stream.write_all(&sent[cut..]).await?;
        } else {
            stream.write_all(&sent).await?;
        }
        got.resize(wanted.len(), 0);
        stream.read_exact(&mut got).await?;
        if got != wanted {
            // After one wrong answer the rest of the stream means nothing.
            eprintln!("wrong: {:?}\nwanted: {:?}", String::from_utf8_lossy(&got), String::from_utf8_lossy(&wanted));
            break;
        }
        done += group;
    }
    Ok(done)
}

/// Sends `bytes`, ends the stream, and reads all that comes back.
async fn exchange(address: &str, bytes: &[u8], step: usize) -> std::io::Result<Vec<u8>> {
    let mut stream = TcpStream::connect(address).await?;
    stream.set_nodelay(true)?;
    for part in bytes.chunks(step) {
        stream.write_all(part).await?;
        if step < 100 {
            tokio::task::yield_now().await;
        }
    }
    stream.shutdown().await?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await?;
    Ok(answer)
}

/// How many rounds got the one right answer.
async fn abuse(address: &str, seed: u64, rounds: usize, valid: &[Case], invalid: &[Case]) -> std::io::Result<usize> {
    let mut random = Random(seed);
    let mut right = 0;
    for _ in 0..rounds {
        let (bytes, answer, step) = match random.below(6) {
            0 | 1 => {
                let case = &invalid[random.below(invalid.len())];
                (case.bytes.clone(), case.answer.clone(), usize::MAX)
            }
            2 => {
                // 0 cannot be in a method, so this is invalid at once.
                let mut bytes = vec![0];
                bytes.extend((0..random.below(3_000)).map(|_| random.below(256) as u8).collect::<Vec<_>>());
                (bytes, response("400 Bad Request", "BadLine"), usize::MAX)
            }
            3 => {
                let case = &valid[random.below(valid.len())];
                (case.bytes[..random.below(case.bytes.len())].to_vec(), Vec::new(), usize::MAX)
            }
            4 => {
                let case = &valid[random.below(valid.len())];
                (case.bytes.clone(), case.answer.clone(), 1)
            }
            _ => {
                // Over the limit of the block (16 KiB), or of the line (8 KiB).
                let (start, class) = if random.below(2) == 0 {
                    (&b"GET / HTTP/1.1\r\nX-Big: "[..], "BadHeaders")
                } else {
                    (&b"GET /"[..], "BadLine")
                };
                let mut bytes = start.to_vec();
                bytes.resize(start.len() + 70_000, b'a');
                (bytes, response("400 Bad Request", class), usize::MAX)
            }
        };
        let got = exchange(address, &bytes, step).await?;
        if got == answer {
            right += 1;
        } else {
            eprintln!(
                "wrong: {:?}\nwanted: {:?}\nsent {} bytes: {:?}",
                String::from_utf8_lossy(&got),
                String::from_utf8_lossy(&answer),
                bytes.len(),
                String::from_utf8_lossy(&bytes[..bytes.len().min(80)])
            );
        }
    }
    Ok(right)
}

#[tokio::main]
async fn main() {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let [address, mode, connections, count] = &words[..] else { panic!("load ADDRESS MODE CONNECTIONS COUNT") };
    let (connections, count): (usize, usize) = (connections.parse().unwrap(), count.parse().unwrap());
    let is_abuse = mode == "abuse";
    assert!(is_abuse || mode == "normal", "no such mode: {mode}");
    let cases = Arc::new(cases());
    let start = Instant::now();
    let clients: Vec<_> = (0..connections)
        .map(|k| {
            let (address, cases) = (address.clone(), cases.clone());
            let seed = 0x9E37_79B9_7F4A_7C15 ^ (k as u64 + 1);
            tokio::spawn(async move {
                let work = async {
                    if is_abuse {
                        abuse(&address, seed, count, &cases.0, &cases.1).await
                    } else {
                        normal(&address, seed, count, &cases.0).await
                    }
                };
                match tokio::time::timeout(Duration::from_secs(900), work).await {
                    Ok(Ok(right)) => right,
                    Ok(Err(error)) => {
                        eprintln!("client {k}: {error}");
                        0
                    }
                    Err(_) => {
                        eprintln!("client {k}: not done after 900 s");
                        0
                    }
                }
            })
        })
        .collect();
    let mut right = 0;
    for client in clients {
        right += client.await.unwrap();
    }
    let (total, seconds) = (connections * count, start.elapsed().as_secs_f64());
    println!(
        "{mode}: {connections} connections x {count}: {right} answered right, {} not, {seconds:.1} s, {:.0} per second",
        total - right,
        right as f64 / seconds
    );
    if right != total {
        std::process::exit(1);
    }
}
