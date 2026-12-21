//! Times calls into libironwire_core.so, the same way as bench/rattle times
//! the parser in native Rattle.
//!
//! Usage:
//!   bench ROUNDS head FILE...       each round parses every file once
//!   bench ROUNDS empty FILE...      as many calls, each with an empty slice:
//!                                   what a call costs with almost no parsing
//!   bench ROUNDS threads N FILE...  `head` on N threads at once; prints one
//!                                   line per thread, its mean time per round
//! `head` and `empty` print each round's time in nanoseconds, then a checksum,
//! which for `head` is the one that bench/rattle prints.

use ironwire_core::{Head, parse_head};
use std::hint::black_box;
use std::sync::Barrier;
use std::time::Instant;

fn value(input: &[u8]) -> usize {
    match parse_head(input) {
        Head::Complete(it) => it.method_len + it.target_len + it.field_count + it.end,
        Head::Partial => 1,
        Head::Invalid(_) => 2,
    }
}

fn threads(rounds: usize, count: usize, inputs: &[Vec<u8>]) {
    let barrier = Barrier::new(count);
    std::thread::scope(|scope| {
        for _ in 0..count {
            scope.spawn(|| {
                barrier.wait();
                let start = Instant::now();
                let mut checksum = 0usize;
                for _ in 0..rounds {
                    for input in inputs {
                        checksum = checksum.wrapping_add(value(input));
                    }
                }
                black_box(checksum);
                println!("{}", start.elapsed().as_nanos() / rounds as u128);
            });
        }
    });
}

fn main() {
    let mut arguments = std::env::args().skip(1);
    let rounds: usize = arguments.next().unwrap().parse().unwrap();
    let mode = arguments.next().unwrap();
    let count = if mode == "threads" { arguments.next().unwrap().parse().unwrap() } else { 1 };
    let mut inputs: Vec<Vec<u8>> = arguments.map(|path| std::fs::read(path).unwrap()).collect();
    match mode.as_str() {
        "threads" => return threads(rounds, count, &inputs),
        "empty" => inputs.iter_mut().for_each(Vec::clear),
        "head" => {}
        _ => panic!("no such mode: {mode}"),
    }
    let mut checksum: usize = 0;
    for _ in 0..rounds {
        let start = Instant::now();
        for input in &inputs {
            checksum = checksum.wrapping_add(value(input));
        }
        println!("{}", start.elapsed().as_nanos());
    }
    println!("checksum {checksum}");
}
