//! What the sample costs: many small pieces of memory, on all processors, as JSON makes them.
//!
//!     cargo run --release -p ironwire-heap --example cost
//!     _RJEM_MALLOC_CONF=prof:false cargo run --release -p ironwire-heap --example cost

use std::hint::black_box;
use std::time::Instant;

ironwire_heap::use_it!();

fn work(rounds: usize) {
    let mut kept: Vec<Vec<u8>> = Vec::new();
    for round in 0..rounds {
        let size = 16 << (round * 7 % 8);
        kept.push(black_box(Vec::with_capacity(size)));
        if kept.len() > 200 {
            kept.swap_remove(round % 200);
        }
    }
}

fn main() {
    const ROUNDS: usize = 20_000_000;
    let mut times: Vec<f64> = (0..9)
        .map(|_| {
            let begin = Instant::now();
            std::thread::scope(|scope| (0..4).for_each(|_| drop(scope.spawn(|| work(ROUNDS)))));
            begin.elapsed().as_secs_f64() * 1e9 / ROUNDS as f64
        })
        .collect();
    times.sort_by(f64::total_cmp);
    println!("{:.1} ns for one piece, asked for and given back ({:.1} to {:.1})", times[4], times[0], times[8]);
}
