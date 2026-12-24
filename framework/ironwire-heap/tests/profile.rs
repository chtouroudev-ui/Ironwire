//! One test, since the program has one allocator and one last profile.

use ironwire_manage::{Manage, ManageConfig};
use ironwire_test::TestClient;
use ironwire_web::measure;
use std::sync::Mutex;

ironwire_heap::use_it!();

static KEPT: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

#[inline(never)]
fn the_function_that_leaks(mebibytes: usize) {
    for _ in 0..mebibytes * 16 {
        KEPT.lock().unwrap().push(vec![1; 65536]);
    }
}

#[inline(never)]
fn another_one_that_holds_much() -> Vec<Vec<u8>> {
    let much = (0..300).map(|_| vec![1; 1 << 20]).collect();
    // Or the last call takes its place, and it is in no profile.
    std::hint::black_box(much)
}

fn allocated() -> f64 {
    let readings = measure::read();
    readings.iter().find(|it| it.metric == &measure::ALLOCATED).expect("it is measured").value
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn it_names_the_function_that_leaks() {
    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    ironwire_heap::measure().unwrap();
    let manage = || Manage::new("shop", "1").heap(ironwire_heap::profile);
    // Not without a token, also not on this machine.
    let error = manage().app(&ManageConfig::default()).err().expect("there is no token");
    assert!(error.to_string().contains("MANAGEMENT_TOKEN"), "{error}");
    let client = TestClient::new(
        manage().app(&ManageConfig { token: Some(TOKEN.into()), ..ManageConfig::default() }).unwrap(),
    );
    assert_eq!(client.get("/heap").send().await.status(), 401);
    let bearer = format!("Bearer {TOKEN}");
    let ask = async |path: &str| client.get(path).header("authorization", &bearer).send().await;

    let much = another_one_that_holds_much();
    let first = ask("/heap").await;
    assert_eq!(first.status(), 200, "{}", first.text());
    assert!(first.text().contains("another_one_that_holds_much"), "{}", first.text());
    assert!(!first.text().contains("ironwire_heap::dump"), "it is no part of it: {}", first.text());
    // Not before the first profile, which keeps the names of the functions: some MiB, or some tens.
    let before = allocated();
    the_function_that_leaks(100);
    let grown = (allocated() - before) / 1048576.0;
    assert!((99.0..130.0).contains(&grown), "{grown}");

    let second = ask("/heap").await.text().to_string();
    let (_, rest) = second.split_once("== What has grown since ==").unwrap_or_else(|| panic!("{second}"));
    let (since, most) = rest.split_once("== What holds the most ==").unwrap();
    let first_block = since.trim_start().split("\n\n").next().unwrap();
    assert!(first_block.contains("the_function_that_leaks"), "{second}");
    let mebibytes: f64 = first_block.split(' ').next().unwrap().parse().unwrap();
    assert!((70.0..140.0).contains(&mebibytes), "{first_block}");
    // What was there before has not grown, and still is the largest.
    assert!(!since.contains("another_one_that_holds_much"), "{second}");
    assert!(most.trim_start().split("\n\n").next().unwrap().contains("another_one_that_holds_much"), "{second}");

    let pprof = ask("/heap?format=pprof").await;
    assert_eq!(pprof.header("content-type"), "application/octet-stream");
    let has = |it: &str| pprof.body().windows(it.len()).any(|part| part == it.as_bytes());
    assert!(has("inuse_space") && has("the_function_that_leaks"));
    if let Ok(path) = std::env::var("KEEP_PROFILE") {
        std::fs::write(path, pprof.body()).unwrap();
    }

    // One at a time, also for those who do not go through `Manage`.
    let begin = std::sync::Barrier::new(4);
    let refused: usize = std::thread::scope(|scope| {
        let ask = || {
            begin.wait();
            ironwire_heap::profile(false).is_err() as usize
        };
        let all: Vec<_> = (0..4).map(|_| scope.spawn(ask)).collect();
        all.into_iter().map(|it| it.join().unwrap()).sum()
    });
    assert!((1..4).contains(&refused), "{refused}");
    let (a, b) = tokio::join!(ask("/heap"), ask("/heap"));
    let mut statuses = [a.status().as_u16(), b.status().as_u16()];
    statuses.sort();
    assert!(statuses == [200, 429] || statuses == [200, 200], "{statuses:?}");
    drop(much);
}
