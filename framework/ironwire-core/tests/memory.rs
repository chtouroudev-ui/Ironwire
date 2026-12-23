//! What threads that called the library leave behind once they have ended.
//!
//! At its first call, a thread that Rattle did not start gets a Rattle stack
//! of 8 MiB (of address space, not of memory), which goes when it ends. Some
//! functions also allocate in the library's own heap, and free it before they
//! return. This file has one test, since it measures the whole process.

mod common;

use common::{File, files, wrong_answers};
use ironwire_core::{RouteTable, push_content_length, push_field, push_status};
use std::sync::Arc;
use std::time::Duration;

fn mappings() -> usize {
    std::fs::read_to_string("/proc/self/maps").unwrap().lines().count()
}

/// Memory in use, in KiB.
fn resident() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|it| it.strip_prefix("VmRSS:")).unwrap();
    line.trim().trim_end_matches(" kB").parse().unwrap()
}

/// Every function that allocates, 20 times, and every file once.
fn wrong_calls(files: &[File]) -> usize {
    let mut wrong = wrong_answers(files);
    for n in 0..20 {
        let mut out = Vec::new();
        push_status(&mut out, 200, b"OK");
        push_field(&mut out, b"Content-Type", b"application/json");
        push_content_length(&mut out, n);
        let good = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {n}\r\n");
        wrong += (out != good.as_bytes()) as usize;
        // Two routes, twice the numbers of one, whatever the library puts per route.
        wrong += (RouteTable::new("GET /\nPOST /a/:b").index().len() != 2 * RouteTable::new("GET /").index().len()) as usize;
    }
    wrong
}

/// Threads that do all that once and end, 50 at a time, on stacks of
/// 32 KiB, much less than a Rattle stack.
fn short_threads(files: &Arc<Vec<File>>, count: usize) -> usize {
    let mut wrong = 0;
    for _ in 0..count / 50 {
        let threads: Vec<_> = (0..50)
            .map(|_| {
                let files = files.clone();
                std::thread::Builder::new().stack_size(32 << 10).spawn(move || wrong_calls(&files)).unwrap()
            })
            .collect();
        wrong += threads.into_iter().map(|it| it.join().unwrap()).sum::<usize>();
    }
    wrong
}

/// Tokio's blocking threads, which end after 1 ms without work.
fn blocking_threads(files: &Arc<Vec<File>>, rounds: usize) -> usize {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .max_blocking_threads(64)
        .thread_keep_alive(Duration::from_millis(1))
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut wrong = 0;
        for _ in 0..rounds {
            let calls: Vec<_> = (0..200)
                .map(|_| {
                    let files = files.clone();
                    tokio::task::spawn_blocking(move || wrong_calls(&files))
                })
                .collect();
            for call in calls {
                wrong += call.await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        wrong
    })
}

#[test]
fn threads_that_end_give_everything_back() {
    let files = Arc::new(files());
    // Both kinds at once, which is when threads that wait to end pile up.
    let pass = |count, rounds| {
        std::thread::scope(|scope| {
            let blocking = scope.spawn(|| blocking_threads(&files, rounds));
            short_threads(&files, count) + blocking.join().unwrap()
        })
    };
    // The first pass fills the caches of both heaps: memory grows by about
    // 6 MiB in it, and hardly in the next ones.
    assert_eq!(pass(20_000, 100), 0);
    let mut last = (mappings(), resident());
    // A leak of one mapping per thread would add 20,000 in each pass, and one of
    // 32 bytes per call that allocates about 100 MiB. How many threads run at once
    // is up to the system, so the caches can still grow in one pass, but not in all.
    let is_steady = (0..4).any(|_| {
        assert_eq!(pass(20_000, 100), 0);
        let (before, now) = (last, (mappings(), resident()));
        println!("mappings: {}, then {}; memory: {} KiB, then {} KiB", before.0, now.0, before.1, now.1);
        last = now;
        now.0 < before.0 + 200 && now.1 < before.1 + (4 << 10)
    });
    assert!(is_steady, "memory or mappings grow with each pass");
}
