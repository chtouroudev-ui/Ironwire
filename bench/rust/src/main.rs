//! Times httparse over the given files, the same way as bench/rattle.
//!
//! Usage: httparse-bench ROUNDS MODE FILE...
//! For `line` and `head`, httparse parses a whole request head, and MODE
//! only sets the number of header slots: 16 for `line` (each input is a
//! request line and an empty block), 100 for `head`, the same limit as the
//! Rattle parser. For `chunked`, each input is a chunked body with no
//! trailer, read with `httparse::parse_chunk_size` the way a server would:
//! size line, data, CRLF, until the last chunk and its empty line.

use std::time::Instant;

fn parse<const SLOTS: usize>(input: &[u8]) -> usize {
    let mut headers = [httparse::EMPTY_HEADER; SLOTS];
    let mut request = httparse::Request::new(&mut headers);
    match request.parse(input) {
        Ok(httparse::Status::Complete(n)) => {
            request.method.map_or(0, |m| m.len()) + request.path.map_or(0, |p| p.len()) + request.headers.len() + n
        }
        Ok(httparse::Status::Partial) => 1,
        Err(_) => 2,
    }
}

fn chunked(input: &[u8]) -> usize {
    let mut pos = 0;
    let mut total = 0;
    loop {
        match httparse::parse_chunk_size(&input[pos..]) {
            Ok(httparse::Status::Complete((h, n))) => {
                let n = n as usize;
                pos += h;
                if n == 0 {
                    return match input.get(pos..pos + 2) {
                        Some(b"\r\n") => total + pos + 2,
                        Some(_) => 2,
                        None => 1,
                    };
                }
                if input.len() - pos < n + 2 {
                    return 1;
                }
                if &input[pos + n..pos + n + 2] != b"\r\n" {
                    return 2;
                }
                total += n;
                pos += n + 2;
            }
            Ok(httparse::Status::Partial) => return 1,
            Err(_) => return 2,
        }
    }
}

fn main() {
    let mut arguments = std::env::args().skip(1);
    let rounds: usize = arguments.next().unwrap().parse().unwrap();
    let mode = arguments.next().unwrap();
    let heads = mode == "head";
    let chunks = mode == "chunked";
    let inputs: Vec<Vec<u8>> = arguments.map(|path| std::fs::read(path).unwrap()).collect();
    let mut checksum: usize = 0;
    for _ in 0..rounds {
        let start = Instant::now();
        for input in &inputs {
            let value = if chunks {
                chunked(input)
            } else if heads {
                parse::<100>(input)
            } else {
                parse::<16>(input)
            };
            checksum = checksum.wrapping_add(value);
        }
        println!("{}", start.elapsed().as_nanos());
    }
    println!("checksum {checksum}");
}
