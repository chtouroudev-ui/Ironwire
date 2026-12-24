//! How much memory the bodies of requests can take, and what is refused before
//! they are read.

use ironwire_test::TestClient;
use ironwire_web::*;
use std::future::pending;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

const LIMIT: usize = 100_000;

fn app() -> App {
    Router::new()
        .route("/", post(async |body: Bytes| body.len().to_string()))
        .route("/panic", post(async |_: Bytes| -> () { panic!("on purpose") }))
        .route("/slow", post(async |_: Bytes| pending::<()>().await))
        .route("/fail", post(async |_: Bytes| StatusCode::BAD_REQUEST))
        .route("/get", get(async || "fine"))
        .with_state(())
}

/// Room for one body of the longest kind.
fn config() -> Config {
    Config { max_body: LIMIT, max_bodies: LIMIT, access_log: false, ..Config::default() }
}

fn sized(path: &str, length: usize) -> Vec<u8> {
    format!("POST {path} HTTP/1.1\r\nHost: a\r\nContent-Length: {length}\r\n\r\n").into_bytes()
}

/// Everything until the server says no more.
async fn status(connection: &mut DuplexStream) -> u16 {
    let mut line = [0; 12];
    connection.read_exact(&mut line).await.unwrap();
    std::str::from_utf8(&line[9..]).unwrap().parse().unwrap()
}

async fn begin(client: &TestClient, bytes: &[u8]) -> DuplexStream {
    let mut connection = client.connect();
    connection.write_all(bytes).await.unwrap();
    // The server has read it when there is nothing else to do.
    tokio::time::sleep(Duration::from_millis(1)).await;
    connection
}

/// Whether there is room for `length` more bytes.
async fn fits(client: &TestClient, length: usize) -> bool {
    let answer = client.post("/").body(vec![b'x'; length]).send().await;
    if answer.status() == 503 {
        assert_eq!((answer.header("connection"), answer.header("retry-after")), ("close", "1"));
    } else {
        assert_eq!((answer.status().as_u16(), answer.text()), (200, &*length.to_string()));
    }
    answer.status() == 200
}

#[tokio::test(start_paused = true)]
async fn bytes_count_as_they_arrive() {
    let client = TestClient::with_config(app(), config());
    // A length that is only announced takes nothing.
    let mut one = begin(&client, &sized("/", LIMIT)).await;
    assert!(fits(&client, LIMIT).await);
    // The first 8 KiB do not count, neither for this one nor for the others.
    for (more, left) in [(40_000, 60_000 + 2 * 8192), (59_999, 1 + 2 * 8192)] {
        for piece in vec![b'x'; more].chunks(10_000) {
            one.write_all(piece).await.unwrap();
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(!fits(&client, left + 1).await, "{left}");
        assert!(fits(&client, left).await, "{left}");
    }
    // Others go on as before.
    assert_eq!(client.get("/get").send().await.text(), "fine");
    one.write_all(b"x").await.unwrap();
    assert_eq!(status(&mut one).await, 200);
    // The connection is still there, and holds nothing.
    assert!(fits(&client, LIMIT).await);
}

#[tokio::test(start_paused = true)]
async fn chunks_count_too() {
    let client = TestClient::with_config(app(), config());
    let head = "POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n";
    // Three whole chunks, and a part of the next.
    let chunk = format!("{:x}\r\n{}\r\n", 10_000, "x".repeat(10_000));
    let text = format!("{head}{chunk}{chunk}{chunk}{:x}\r\n{}", 20_000, "x".repeat(10_000));
    let mut one = client.connect();
    for piece in text.as_bytes().chunks(7_000) {
        one.write_all(piece).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(!fits(&client, 76_400).await);
    assert!(fits(&client, 76_000).await);
    one.write_all(format!("{}\r\n0\r\n", "x".repeat(10_000)).as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert!(!fits(&client, 66_400).await);
    one.write_all(b"\r\n").await.unwrap();
    assert_eq!(status(&mut one).await, 200);
    assert!(fits(&client, LIMIT).await);
}

#[tokio::test(start_paused = true)]
async fn every_way_out_gives_the_room_back() {
    let limits = Config { read_timeout: Duration::from_secs(5), request_timeout: Duration::from_secs(7), ..config() };
    let client = TestClient::with_config(app(), limits);
    let body = vec![b'x'; 90_000];
    let send = async |path: &str| begin(&client, &[sized(path, body.len()), body.clone()].concat()).await;

    // The client hangs up.
    let one = begin(&client, &[&sized("/", LIMIT), &body[..60_000]].concat()).await;
    assert!(!fits(&client, 57_000).await);
    drop(one);
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert!(fits(&client, LIMIT).await, "after a client that hung up");

    // It takes too long.
    let _one = begin(&client, &[&sized("/", LIMIT), &body[..60_000]].concat()).await;
    assert!(!fits(&client, 57_000).await);
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(fits(&client, LIMIT).await, "after a client that was too slow");

    // The handler fails, or panics.
    for (path, expected) in [("/fail", 400), ("/panic", 500), ("/none", 404)] {
        let mut one = send(path).await;
        assert_eq!(status(&mut one).await, expected);
        assert!(fits(&client, LIMIT).await, "after {path}");
    }

    // The handler takes too long, and holds the body until then.
    let mut one = send("/slow").await;
    assert!(!fits(&client, 26_400).await);
    assert_eq!(status(&mut one).await, 503);
    assert!(fits(&client, LIMIT).await, "after a handler that was too slow");

    // The chunks are not valid.
    let head = "POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n";
    let text = format!("{head}{:x}\r\n{}\r\nno chunk\r\n", 60_000, "x".repeat(60_000));
    let mut one = begin(&client, text.as_bytes()).await;
    assert_eq!(status(&mut one).await, 400);
    assert!(fits(&client, LIMIT).await, "after chunks that are not valid");

    // Too much: the one that is refused holds nothing, though its client stays.
    let mut all = Vec::new();
    for _ in 0..20 {
        all.push(begin(&client, &[&sized("/", LIMIT), &body[..30_000]].concat()).await);
    }
    assert!(fits(&client, 10_000).await, "beside four that wait");
    for one in &mut all[4..] {
        assert_eq!(status(one).await, 503);
    }
}

#[tokio::test(start_paused = true)]
async fn the_limit_is_never_below_one_body() {
    let client = TestClient::with_config(app(), Config { max_bodies: 0, ..config() });
    assert!(fits(&client, LIMIT).await);
    assert_eq!(client.post("/").body(vec![0; LIMIT + 1]).send().await.status(), 413);
}

/// The defaults hold without any setting.
#[tokio::test]
async fn bodies_have_a_limit_together() {
    // But for the time, which a slow machine may need.
    let upload_grace = Duration::from_secs(60);
    let config = Config { access_log: false, upload_grace, ..Config::default() };
    let length = config.max_body;
    let client = TestClient::with_config(app(), config);
    let body = [sized("/", length), vec![b'x'; length - 1]].concat();
    let mut open = Vec::new();
    let mut refused = 0;
    for _ in 0..(100 << 20) / length {
        let mut one = client.connect();
        let _ = one.write_all(&body).await;
        let wait = tokio::time::timeout(Duration::from_millis(2), status(&mut one));
        if let Ok(status) = wait.await {
            assert_eq!(status, 503);
            refused += 1;
        }
        open.push(one);
    }
    // 64 of the 100 MiB fit, but for a rounding.
    assert!((130..=150).contains(&refused), "{refused}");
    // Short ones go on, while no long one fits.
    for length in [0, 1, 500, 8192] {
        assert!(fits(&client, length).await, "{length}");
    }
    assert!(!fits(&client, length).await);
    drop(open);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(fits(&client, length).await);
}

/// Sends pieces of a body, each a second after the one before, and then waits.
/// Returns the status, and after how many seconds it came.
async fn upload(config: Config, length: usize, pieces: &[usize]) -> (u16, u64) {
    let client = TestClient::with_config(app(), config);
    let mut one = client.connect();
    let start = tokio::time::Instant::now();
    one.write_all(&sized("/", length)).await.unwrap();
    for piece in pieces {
        let mut line = [0; 12];
        if let Ok(read) = tokio::time::timeout(Duration::from_secs(1), one.read_exact(&mut line)).await {
            read.unwrap();
            return (std::str::from_utf8(&line[9..]).unwrap().parse().unwrap(), start.elapsed().as_secs());
        }
        one.write_all(&vec![b'x'; *piece]).await.unwrap();
    }
    (status(&mut one).await, start.elapsed().as_secs())
}

#[tokio::test(start_paused = true)]
async fn a_body_has_to_keep_coming() {
    let config = || Config { read_timeout: Duration::from_secs(100), max_body: 200_000, ..config() };
    // Nothing at all, and then nothing after a lot: what came before does not
    // buy more than the grace.
    assert_eq!(upload(config(), 1000, &[]).await, (408, 5));
    assert_eq!(upload(config(), 100_000, &[99_999]).await, (408, 6));
    // Too slow, but not by much.
    let (status, seconds) = upload(config(), 100_000, &[512; 60]).await;
    assert!(status == 408 && (8..=11).contains(&seconds), "{status} after {seconds}");
    // Slow but steady, and one with pauses of 4 seconds.
    assert_eq!(upload(config(), 60 * 1100, &[1100; 60]).await, (200, 60));
    assert_eq!(upload(config(), 40_000, &[8_000, 0, 0, 0, 8_000, 0, 0, 0, 8_000, 0, 0, 0, 16_000]).await, (200, 13));
    // Without the limit, the whole request still has one, and gets no answer.
    assert_eq!(upload(Config { min_upload_rate: 0, ..config() }, 2, &[1, 0, 0, 0, 0, 0, 0, 0, 0, 1]).await, (200, 10));
}

#[tokio::test(start_paused = true)]
async fn a_slow_body_gives_its_room_back() {
    let client = TestClient::with_config(app(), config());
    let mut one = begin(&client, &[sized("/", LIMIT), vec![b'x'; LIMIT - 1]].concat()).await;
    assert!(!fits(&client, 20_000).await);
    let mut rest = String::new();
    one.read_to_string(&mut rest).await.unwrap();
    assert!(rest.starts_with("HTTP/1.1 408 ") && rest.contains("connection: close"), "{rest}");
    assert!(fits(&client, LIMIT).await);
}

#[tokio::test(start_paused = true)]
async fn a_head_can_be_refused_before_its_body() {
    let asked = Arc::new(AtomicUsize::new(0));
    let router = Router::new()
        .route("/", post(async |body: Bytes| body.len().to_string()).get(async || "fine"))
        .before_body(async |asked: Arc<AtomicUsize>, request: Request<()>| {
            asked.fetch_add(1, Ordering::SeqCst);
            match request.headers().get("x-key").map(HeaderValue::as_bytes) {
                Some(b"good") => Ok(()),
                Some(b"panic") => panic!("on purpose"),
                Some(b"slow") => pending().await,
                _ => Err(AppError::new(StatusCode::UNAUTHORIZED).with_detail("No key.")),
            }
        });
    let client = TestClient::with_config(router.with_state(asked.clone()), config());
    let head = |key: &str| format!("POST / HTTP/1.1\r\nHost: a\r\nX-Key: {key}\r\nExpect: 100-continue\r\n");

    // Refused with the head alone, and never told to go on.
    for (key, expected) in [("bad", 401), ("panic", 500), ("slow", 503)] {
        let mut one = begin(&client, format!("{}Content-Length: 50000\r\n\r\n", head(key)).as_bytes()).await;
        assert_eq!(status(&mut one).await, expected, "{key}");
        let mut rest = String::new();
        one.read_to_string(&mut rest).await.unwrap();
        assert!(rest.contains("connection: close"), "{rest}");
    }
    let mut one = begin(&client, format!("{}Transfer-Encoding: chunked\r\n\r\n", head("bad")).as_bytes()).await;
    assert_eq!(status(&mut one).await, 401);

    // Once for a request, however its body comes.
    asked.store(0, Ordering::SeqCst);
    let mut one = begin(&client, format!("{}Content-Length: 3\r\n\r\n", head("good")).as_bytes()).await;
    let mut line = [0; 25];
    one.read_exact(&mut line).await.unwrap();
    assert_eq!(&line, b"HTTP/1.1 100 Continue\r\n\r\n");
    for byte in b"abc" {
        one.write_all(&[*byte]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert_eq!(status(&mut one).await, 200);
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    // All of it at once, after another on the same connection.
    let both = "GET / HTTP/1.1\r\nHost: a\r\n\r\nPOST / HTTP/1.1\r\nHost: a\r\nX-Key: good\r\nContent-Length: 2\r\nConnection: close\r\n\r\nab";
    let answers = String::from_utf8(client.raw(both.as_bytes()).await).unwrap();
    assert!(answers.contains("fine") && answers.ends_with("\r\n\r\n2"), "{answers}");
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    // Not for one without a body.
    assert_eq!(client.get("/").send().await.text(), "fine");
    assert_eq!(asked.load(Ordering::SeqCst), 2);
}

/// The limit of one body is none for what comes after it.
#[tokio::test(start_paused = true)]
async fn a_pause_after_a_body_is_no_slow_body() {
    let client = TestClient::with_config(app(), config());
    let mut one = client.connect();
    for _ in 0..3 {
        one.write_all(&sized("/", 2)).await.unwrap();
        one.write_all(b"x").await.unwrap();
        tokio::time::sleep(Duration::from_secs(4)).await;
        one.write_all(b"x").await.unwrap();
        tokio::time::sleep(Duration::from_secs(8)).await;
        let mut answer = [0; 4096];
        let count = one.read(&mut answer).await.unwrap();
        assert!(answer[..count].starts_with(b"HTTP/1.1 200 "));
    }
}

/// The whole server, which is this thread, stands still for longer than a body may be behind. The client is not
/// to blame for that, but it is if it still sends nothing after it.
#[tokio::test]
async fn a_server_that_stands_still() {
    let grace = Duration::from_millis(500);
    let config = Config { upload_grace: grace, read_timeout: Duration::from_secs(20), ..config() };
    let client = TestClient::with_config(app(), config);
    for (rest, expected) in [(9, 200), (0, 408)] {
        let mut one = client.connect();
        one.write_all(&[sized("/", 10), vec![b'x'; 1]].concat()).await.unwrap();
        tokio::time::sleep(grace / 10).await;
        std::thread::sleep(grace * 3);
        // The server is there again before the client is.
        tokio::time::sleep(grace / 10).await;
        one.write_all(&vec![b'x'; rest]).await.unwrap();
        assert_eq!(status(&mut one).await, expected);
    }
}
