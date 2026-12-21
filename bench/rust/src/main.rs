//! Times httparse over the given files, the same way as bench/rattle.
//!
//! Usage: httparse-bench ROUNDS MODE FILE...
//! httparse always parses a whole request head. MODE only sets the number
//! of header slots: 16 for `line` (each input is a request line and an empty
//! block), 100 for `head`, the same limit as the Rattle parser.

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

fn main() {
    let mut arguments = std::env::args().skip(1);
    let rounds: usize = arguments.next().unwrap().parse().unwrap();
    let heads = arguments.next().unwrap() == "head";
    let inputs: Vec<Vec<u8>> = arguments.map(|path| std::fs::read(path).unwrap()).collect();
    let mut checksum: usize = 0;
    for _ in 0..rounds {
        let start = Instant::now();
        for input in &inputs {
            let value = if heads { parse::<100>(input) } else { parse::<16>(input) };
            checksum = checksum.wrapping_add(value);
        }
        println!("{}", start.elapsed().as_nanos());
    }
    println!("checksum {checksum}");
}
