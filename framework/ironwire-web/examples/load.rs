//! Load for examples/demo.rs, with the status and the body of every answer
//! checked. The answers are read with httparse, not with Ironwire's parser.
//!
//! Usage:
//!   load ADDRESS normal CONNECTIONS REQUESTS  keep-alive clients that send
//!                                 groups of 1 to 16 requests, some of them cut
//!                                 in two writes
//!   load ADDRESS abuse CONNECTIONS ROUNDS     one connection per round: requests
//!                                 that are invalid, ambiguous, too long, cut, or
//!                                 sent byte by byte, and clients that hang up
//! It exits with status 1 if any answer was wrong or missing.

use ironwire_test::TestResponse;
use std::io;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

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

/// What an answer has to be. No body stands for any problem+json.
struct Wanted {
    status: u16,
    body: Option<Vec<u8>>,
}

fn ok(body: impl Into<Vec<u8>>) -> Wanted {
    Wanted { status: 200, body: Some(body.into()) }
}

fn problem(status: u16) -> Wanted {
    Wanted { status, body: None }
}

/// Adds a valid request to `out`, and says what its answer has to be.
fn request(random: &mut Random, out: &mut Vec<u8>) -> Wanted {
    let mut add = |text: String| out.extend_from_slice(text.as_bytes());
    let host = "Host: localhost\r\n";
    match random.below(9) {
        0 => {
            add(format!("GET / HTTP/1.1\r\n{host}\r\n"));
            ok("Ironwire: HTTP parsing and routing proven in Rattle.\n")
        }
        1 => {
            let id = random.below(usize::MAX);
            add(format!("GET /users/{id} HTTP/1.1\r\n{host}Accept: */*\r\nUser-Agent: load\r\n\r\n"));
            ok(format!("{{\"id\":{id}}}"))
        }
        2 => {
            let most = if random.below(20) == 0 { 200_000 } else { 200 };
            let body = "x".repeat(random.below(most));
            add(format!("POST /echo HTTP/1.1\r\n{host}Content-Length: {}\r\n\r\n{body}", body.len()));
            ok(body)
        }
        3 => {
            let mut all = String::new();
            add(format!("POST /echo HTTP/1.1\r\n{host}Transfer-Encoding: chunked\r\n\r\n"));
            for _ in 0..random.below(5) {
                let data = "y".repeat(1 + random.below(300));
                add(format!("{:x}\r\n{data}\r\n", data.len()));
                all.push_str(&data);
            }
            add("0\r\n\r\n".to_string());
            ok(all)
        }
        4 => {
            add(format!("GET /search?q=caf%C3%A9&page=2 HTTP/1.1\r\n{host}\r\n"));
            ok("q decodes to 5 bytes\n")
        }
        5 => {
            add(format!("GET /nothing/here HTTP/1.1\r\n{host}\r\n"));
            problem(404)
        }
        6 => {
            add(format!("DELETE /echo HTTP/1.1\r\n{host}\r\n"));
            problem(405)
        }
        7 => {
            add(format!("GET /users/x HTTP/1.1\r\n{host}\r\n"));
            problem(400)
        }
        _ => {
            add(format!("GET /search HTTP/1.1\r\n{host}\r\n"));
            problem(400)
        }
    }
}

/// The length of the first response in `bytes`, if it is whole. All those of
/// the demo have a `Content-Length`.
fn whole(bytes: &[u8]) -> Option<usize> {
    let mut fields = [httparse::EMPTY_HEADER; 32];
    let mut head = httparse::Response::new(&mut fields);
    let httparse::Status::Complete(start) = head.parse(bytes).ok()? else { return None };
    let length = head.headers.iter().find(|it| it.name.eq_ignore_ascii_case("content-length"))?;
    let end = start + std::str::from_utf8(length.value).ok()?.parse::<usize>().ok()?;
    (bytes.len() >= end).then_some(end)
}

/// Whether `bytes` starts with the wanted answer, whose length it returns.
fn check(bytes: &[u8], wanted: &Wanted) -> Option<usize> {
    let end = whole(bytes)?;
    let (response, _) = TestResponse::parse(&bytes[..end], false);
    let right = match &wanted.body {
        Some(body) => response.body() == body,
        None => {
            response.header("content-type") == "application/problem+json"
                && response.text().contains(&format!("\"status\":{}", wanted.status))
        }
    };
    if response.status() == wanted.status && right && !response.header("x-request-id").is_empty() {
        return Some(end);
    }
    eprintln!("wrong: {:?}\nwanted: {}", String::from_utf8_lossy(&bytes[..end.min(500)]), wanted.status);
    None
}

async fn connect(address: &str) -> io::Result<TcpStream> {
    let stream = TcpStream::connect(address).await?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

/// The most requests that a connection carries (crates/lifecycle).
const MOST: usize = 1000;

/// How many of `requests` were answered right.
async fn normal(address: &str, seed: u64, requests: usize) -> io::Result<usize> {
    let mut random = Random(seed);
    let mut stream = connect(address).await?;
    let (mut sent, mut got) = (Vec::new(), Vec::new());
    let (mut done, mut used) = (0, 0);
    while done < requests {
        if used == MOST {
            // It said `Connection: close`, and does it.
            if stream.read_buf(&mut got).await? != 0 {
                eprintln!("bytes after the last answer");
                return Ok(done);
            }
            stream = connect(address).await?;
            used = 0;
        }
        let group = (1 + random.below(16)).min(requests - done).min(MOST - used);
        sent.clear();
        let wanted: Vec<Wanted> = (0..group).map(|_| request(&mut random, &mut sent)).collect();
        let cut = if random.below(8) == 0 { random.below(sent.len()) } else { sent.len() };
        let (mut read, mut write) = stream.split();
        let send = async {
            write.write_all(&sent[..cut]).await?;
            tokio::task::yield_now().await;
            write.write_all(&sent[cut..]).await
        };
        // At the same time, since long answers can fill the pipe.
        let receive = async {
            let mut right = 0;
            for wanted in &wanted {
                while whole(&got).is_none() {
                    if read.read_buf(&mut got).await? == 0 {
                        eprintln!("no answer");
                        return Ok(right);
                    }
                }
                let Some(end) = check(&got, wanted) else { return Ok(right) };
                got.drain(..end);
                right += 1;
            }
            Ok::<usize, io::Error>(right)
        };
        let (_, right) = tokio::try_join!(send, receive)?;
        done += right;
        used += right;
        if right != group {
            // After one wrong answer the rest of the stream means nothing.
            break;
        }
    }
    Ok(done)
}

/// Sends `bytes`, ends the stream, and reads all that comes back.
async fn exchange(address: &str, bytes: &[u8], step: usize) -> io::Result<Vec<u8>> {
    let mut stream = connect(address).await?;
    let (mut read, mut write) = stream.split();
    let send = async {
        for part in bytes.chunks(step) {
            // The server can hang up before it has read everything.
            if write.write_all(part).await.is_err() {
                return;
            }
            if step < 100 {
                tokio::task::yield_now().await;
            }
        }
        let _ = write.shutdown().await;
    };
    let mut answer = Vec::new();
    let (_, read) = tokio::join!(send, read.read_to_end(&mut answer));
    read?;
    Ok(answer)
}

/// How many rounds got the right answers, and nothing else.
async fn abuse(address: &str, seed: u64, rounds: usize) -> io::Result<usize> {
    let mut random = Random(seed);
    let mut right = 0;
    for _ in 0..rounds {
        let text = |it: &str| it.as_bytes().to_vec();
        let (bytes, wanted, step) = match random.below(14) {
            0 => {
                // 0 cannot be in a method, so this is invalid at once.
                let mut bytes = vec![0];
                bytes.extend((0..random.below(3_000)).map(|_| random.below(256) as u8).collect::<Vec<_>>());
                (bytes, vec![problem(400)], usize::MAX)
            }
            1 => {
                let both = "POST /echo HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\n\
                    Transfer-Encoding: chunked\r\n\r\n0\r\n\r\nGET / HTTP/1.1\r\nHost: a\r\n\r\n";
                (text(both), vec![problem(400)], usize::MAX)
            }
            2 => {
                let twice = "POST /echo HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\nhello!";
                (text(twice), vec![problem(400)], usize::MAX)
            }
            3 => {
                let extension = "POST /echo HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5;x=y\r\nhello\r\n";
                (text(extension), vec![problem(400)], usize::MAX)
            }
            4 => {
                let mut bytes = text("GET / HTTP/1.1\r\nX-Big: ");
                bytes.resize(70_000, b'a');
                (bytes, vec![problem(431)], usize::MAX)
            }
            5 => {
                let mut bytes = text("GET /");
                bytes.resize(70_000, b'a');
                (bytes, vec![problem(414)], usize::MAX)
            }
            6 => {
                let mut bytes = text("POST /echo HTTP/1.1\r\nHost: a\r\nContent-Length: 999999999\r\n\r\n");
                bytes.resize(70_000, b'a');
                (bytes, vec![problem(413)], usize::MAX)
            }
            7 => {
                let long = "POST /echo HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\nfffffffffffffff0\r\n";
                (text(long), vec![problem(413)], usize::MAX)
            }
            8 => (text("GET / HTTP/1.1\r\n\r\n"), vec![problem(400)], usize::MAX),
            9 => {
                // Cut somewhere before its end.
                let mut bytes = Vec::new();
                request(&mut random, &mut bytes);
                bytes.truncate(random.below(bytes.len()));
                (bytes, Vec::new(), usize::MAX)
            }
            10 => {
                let bytes = "POST /echo HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\n\r\nhello";
                (text(bytes), vec![ok("hello")], 1)
            }
            11 | 12 => {
                // Good requests, then a bad one, then one that gets no answer.
                let mut bytes = Vec::new();
                let count = random.below(5);
                let mut wanted: Vec<_> = (0..count).map(|_| request(&mut random, &mut bytes)).collect();
                bytes.extend_from_slice(b"GET / HTTP/3.0\r\n\r\nGET / HTTP/1.1\r\nHost: a\r\n\r\n");
                wanted.push(problem(400));
                (bytes, wanted, usize::MAX)
            }
            _ => {
                // Hangs up without a look at the answers, which resets the
                // connection while the server writes.
                let mut bytes = Vec::new();
                (0..16).for_each(|_| drop(request(&mut random, &mut bytes)));
                let mut stream = connect(address).await?;
                let _ = stream.write_all(&bytes).await;
                right += 1;
                continue;
            }
        };
        let got = exchange(address, &bytes, step).await?;
        let mut at = 0;
        let good = wanted.iter().all(|it| {
            let end = check(&got[at..], it);
            at += end.unwrap_or(0);
            end.is_some()
        });
        if good && at == got.len() {
            right += 1;
        } else {
            eprintln!(
                "wrong: {:?}\nsent {} bytes: {:?}",
                String::from_utf8_lossy(&got[..got.len().min(500)]),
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
    let start = Instant::now();
    let clients: Vec<_> = (0..connections)
        .map(|k| {
            let address = address.clone();
            let seed = 0x9E37_79B9_7F4A_7C15 ^ (k as u64 + 1);
            tokio::spawn(async move {
                let work = async {
                    if is_abuse { abuse(&address, seed, count).await } else { normal(&address, seed, count).await }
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
