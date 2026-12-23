#![no_main]
//! Queries of GraphQL, with the stack that a thread of Tokio has. Each gets an answer, and soon.

use ironwire_fuzz::{GRAPHQL, runtime, talk};
use libfuzzer_sys::fuzz_target;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

type Ends = Mutex<(SyncSender<Vec<u8>>, Receiver<Vec<u8>>)>;

static THREAD: LazyLock<Ends> = LazyLock::new(|| {
    let (ask, asked) = sync_channel::<Vec<u8>>(0);
    let (tell, told) = sync_channel(0);
    let work = move || {
        let runtime = runtime();
        while let Ok(request) = asked.recv() {
            let answer = runtime.block_on(talk(async |io| GRAPHQL.connection(io, None).await, &[&request]));
            tell.send(answer).unwrap();
        }
    };
    // The default of Tokio.
    std::thread::Builder::new().stack_size(2 << 20).spawn(work).unwrap();
    Mutex::new((ask, told))
});

fuzz_target!(|query: &str| {
    // As JSON, by hand: what a client can write in a text.
    let mut body = String::from("{\"query\":\"");
    for letter in query.chars() {
        match letter {
            '"' => body.push_str("\\\""),
            '\\' => body.push_str("\\\\"),
            it if it < ' ' => body.push_str(&format!("\\u{:04x}", it as u32)),
            it => body.push(it),
        }
    }
    body.push_str("\"}");
    if body.len() > 200 << 10 {
        return;
    }
    let head = format!(
        "POST /graphql HTTP/1.1\r\nHost: a\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let start = Instant::now();
    let ends = THREAD.lock().unwrap();
    ends.0.send((head + &body).into_bytes()).unwrap();
    let answer = ends.1.recv().unwrap();
    assert!(answer.starts_with(b"HTTP/1.1 200 "), "{:?}", String::from_utf8_lossy(&answer));
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
});
