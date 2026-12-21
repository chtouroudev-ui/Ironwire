//! Times httparse over the given files, the same way as bench/rattle.
//!
//! Usage: httparse-bench ROUNDS FILE...
//! httparse parses a whole request head, so each input gets an empty header
//! block ("\r\n") appended when it is loaded; scripts/bench.sh gives the
//! Rattle driver the same bytes.

use std::time::Instant;

fn main() {
    let mut arguments = std::env::args().skip(1);
    let rounds: usize = arguments.next().unwrap().parse().unwrap();
    let inputs: Vec<Vec<u8>> = arguments.map(|path| std::fs::read(path).unwrap()).collect();
    let mut checksum: usize = 0;
    for _ in 0..rounds {
        let start = Instant::now();
        for input in &inputs {
            let mut headers = [httparse::EMPTY_HEADER; 16];
            let mut request = httparse::Request::new(&mut headers);
            checksum = checksum.wrapping_add(match request.parse(input) {
                Ok(httparse::Status::Complete(n)) => {
                    request.method.map_or(0, |m| m.len()) + request.path.map_or(0, |p| p.len()) + n
                }
                Ok(httparse::Status::Partial) => 1,
                Err(_) => 2,
            });
        }
        println!("{}", start.elapsed().as_nanos());
    }
    println!("checksum {checksum}");
}
