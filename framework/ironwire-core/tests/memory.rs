//! What threads that called the library leave mapped once they have ended.
//!
//! At its first call, a thread that Rattle did not start gets a Rattle stack
//! of 8 MiB (of address space, not of memory), which goes when it ends. This
//! file has one test, since it counts the mappings of the whole process.

mod common;

use common::{File, files, wrong_answers};
use std::sync::Arc;
use std::time::Duration;

fn mappings() -> usize {
    std::fs::read_to_string("/proc/self/maps").unwrap().lines().count()
}

/// Threads that parse every file once and end, 50 at a time, on stacks of
/// 32 KiB, much less than a Rattle stack.
fn short_threads(files: &Arc<Vec<File>>, count: usize) -> usize {
    let mut wrong = 0;
    for _ in 0..count / 50 {
        let threads: Vec<_> = (0..50)
            .map(|_| {
                let files = files.clone();
                std::thread::Builder::new().stack_size(32 << 10).spawn(move || wrong_answers(&files)).unwrap()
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
                    tokio::task::spawn_blocking(move || wrong_answers(&files))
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
fn threads_that_end_give_back_what_they_mapped() {
    let files = Arc::new(files());
    // Both kinds at once, which is when threads that wait to end pile up.
    let pass = |count, rounds| {
        std::thread::scope(|scope| {
            let blocking = scope.spawn(|| blocking_threads(&files, rounds));
            short_threads(&files, count) + blocking.join().unwrap()
        })
    };
    // The first pass fills libc's own caches of stacks and arenas.
    assert_eq!(pass(2_000, 20), 0);
    let before = mappings();
    assert_eq!(pass(20_000, 100), 0);
    let after = mappings();
    println!("mappings: {before} after the first threads, {after} after 20,000 more");
    // A leak of one mapping per thread would add 20,000.
    assert!(after < before + 200, "mappings grew from {before} to {after}");
}
