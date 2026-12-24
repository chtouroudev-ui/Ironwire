//! Programs that leak, which have to be found and named, and healthy ones that must not be.
//!
//! Each is this program again, started with `LEAK` as what to do. A minute is a second there, so
//! that a test takes no day: `growth.rs` has tests with days.

use ironwire_cache::Cache;
use ironwire_telemetry::{GrowthConfig, HttpLayer, Telemetry, watch};
use ironwire_web::{Config, Router, Server, State, get};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

const WARNING: &str = "something keeps growing, and may be a leak";

/// What each request of a program does.
#[derive(Clone)]
struct Program {
    what: String,
    map: Arc<Mutex<Vec<Vec<u8>>>>,
    sockets: Arc<Mutex<Vec<TcpStream>>>,
    mails: mpsc::UnboundedSender<[u8; 1000]>,
    cache: Cache<usize, Vec<u8>>,
    count: Arc<AtomicUsize>,
    begin: Instant,
    /// Where nothing is ever sent.
    silent: u16,
}

async fn work(State(it): State<Program>) -> String {
    let count = it.count.fetch_add(1, Ordering::Relaxed);
    let seconds = it.begin.elapsed().as_secs_f64();
    match it.what.as_str() {
        "map" => it.map.lock().unwrap().push(vec![1; 200_000]),
        "tasks" => {
            tokio::spawn(async {
                let _held = [1_u8; 1000];
                std::future::pending::<()>().await;
                std::hint::black_box(&_held);
            });
        }
        "sockets" => {
            let socket = TcpStream::connect(("127.0.0.1", it.silent)).await.unwrap();
            it.sockets.lock().unwrap().push(socket);
        }
        "channel" => it.mails.send([1; 1000]).unwrap(),
        // Up to 150 MiB, first fast and then slowly.
        "warm" => {
            let wanted = 1500.0 * (1.0 - (-seconds / 2.0).exp());
            let mut map = it.map.lock().unwrap();
            while (map.len() as f64) < wanted {
                map.push(vec![1; 100_000]);
            }
        }
        // More memory while there is more to do, and less later.
        "waves" => {
            let held = vec![1_u8; 1_000_000];
            tokio::time::sleep(Duration::from_millis(200)).await;
            std::hint::black_box(&held);
        }
        // 100 MiB when it is full.
        "cache" => {
            let _ = it.cache.get_or_load(count, async || Ok::<_, ironwire_web::AppError>(vec![1; 200_000])).await;
        }
        other => panic!("{other}"),
    }
    count.to_string()
}

async fn live(what: String) {
    let growth = GrowthConfig {
        warm_up: Duration::from_secs(2),
        memory: 16,
        count: 50,
        interval: Duration::from_millis(100),
        ..GrowthConfig::default()
    };
    let _telemetry = Telemetry::start_with("leaks", growth).unwrap();
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut taken = Vec::new();
        while let Ok((socket, _)) = silent.accept().await {
            taken.push(socket);
        }
    });
    let (mails, unread) = mpsc::unbounded_channel();
    let _watch = watch("mails to send", move || unread.len());
    let program = Program {
        what: what.clone(),
        map: Arc::default(),
        sockets: Arc::default(),
        mails,
        cache: Cache::new(500, Duration::from_secs(3600)).named("pictures"),
        count: Arc::default(),
        begin: Instant::now(),
        silent: port,
    };
    let app = Router::new().route("/", get(work)).layer(HttpLayer::new()).with_state(program.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let config = Config { access_log: false, max_connections: 4096, max_connections_per_address: 4096, ..Config::default() };
    tokio::spawn(Server::new(app, config).serve(listener, std::future::pending()));
    // About 30 requests a second, each on a connection of its own.
    loop {
        let seconds = program.begin.elapsed().as_secs_f64();
        let pause = if what == "waves" { 5.0 + 95.0 * (0.5 + 0.5 * (seconds * 0.9).cos()) } else { 30.0 };
        tokio::spawn(async move {
            let mut to = TcpStream::connect(address).await.unwrap();
            to.write_all(b"GET / HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").await.unwrap();
            let mut answer = String::new();
            to.read_to_string(&mut answer).await.unwrap();
            assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        });
        tokio::time::sleep(Duration::from_micros((pause * 1000.0) as u64)).await;
    }
}

/// Ends with the test, also if that fails.
struct Ended(Child);

impl Drop for Ended {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The first warning of a program, or None after `longest`.
fn first_warning(what: &str, longest: Duration) -> Option<String> {
    let mut program = Command::new(std::env::current_exe().unwrap());
    program.args(["--exact", "one_of_them", "--ignored", "--nocapture"]).env("LEAK", what);
    program.env("RUST_LOG", "warn").env("NO_COLOR", "1").stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = Ended(program.spawn().unwrap());
    let lines = BufReader::new(child.0.stderr.take().unwrap()).lines();
    let (send, get) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || lines.map_while(Result::ok).for_each(|it| drop(send.send(it))));
    let end = Instant::now() + longest;
    let warning = loop {
        match get.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok(line) if line.contains(WARNING) => break Some(line),
            Ok(line) => assert!(!line.contains("panicked"), "{what}: {line}"),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break None,
            Err(error) => panic!("{what} has ended: {error}"),
        }
    };
    drop(child);
    reader.join().unwrap();
    warning
}

/// Not a test: what the others start.
#[test]
#[ignore = "the others start it"]
fn one_of_them() {
    let Ok(what) = std::env::var("LEAK") else { return };
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap().block_on(live(what));
}

fn is_found(what: &str, growing: &str, likely: &str) {
    let warning = first_warning(what, Duration::from_secs(60)).unwrap_or_else(|| panic!("{what} was not found"));
    assert!(warning.contains(growing) && warning.contains(likely), "{what}: {warning}");
}

#[test]
fn a_map_without_a_limit() {
    is_found("map", "memory of the process", "a map, a list, a channel or a cache without a limit");
}

#[test]
fn tasks_that_never_end() {
    is_found("tasks", "tasks", "tasks that never end");
}

#[test]
fn sockets_that_stay_open() {
    is_found("sockets", "open files and sockets", "sockets that stay open");
}

#[test]
fn a_channel_that_nobody_reads() {
    is_found("channel", "`mails to send`", "does anything take from it?");
}

#[test]
fn healthy_ones() {
    let quiet = ["warm", "waves", "cache"].map(|what| {
        std::thread::spawn(move || assert_eq!(first_warning(what, Duration::from_secs(40)), None, "{what}"))
    });
    for it in quiet {
        it.join().unwrap();
    }
}
