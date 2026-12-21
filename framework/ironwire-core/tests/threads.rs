//! Calls from Tokio's workers and from blocking threads that come and go. Each
//! answer is checked. tests/memory.rs has the threads with small stacks.

mod common;

use common::{files, wrong_answers};
use std::sync::Arc;
use std::time::Duration;

#[test]
fn many_tasks_on_a_multi_threaded_runtime() {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(8).build().unwrap();
    let wrong = runtime.block_on(async {
        let files = Arc::new(files());
        let tasks: Vec<_> = (0..2_000)
            .map(|_| {
                let files = files.clone();
                tokio::spawn(async move {
                    let mut wrong = 0;
                    for _ in 0..20 {
                        wrong += wrong_answers(&files);
                        // The task may go on, on another worker.
                        tokio::task::yield_now().await;
                    }
                    wrong
                })
            })
            .collect();
        let mut wrong = 0;
        for task in tasks {
            wrong += task.await.unwrap();
        }
        wrong
    });
    assert_eq!(wrong, 0);
}

#[test]
fn blocking_threads_that_start_and_end() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .max_blocking_threads(64)
        // Idle threads end almost at once, so later calls start new ones.
        .thread_keep_alive(Duration::from_millis(1))
        .enable_time()
        .build()
        .unwrap();
    let wrong = runtime.block_on(async {
        let files = Arc::new(files());
        let mut wrong = 0;
        for _ in 0..50 {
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
    });
    assert_eq!(wrong, 0);
}
