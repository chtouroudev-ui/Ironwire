//! Forms with files through a real server, to a disk and to a real store that speaks S3. The last needs what
//! `scripts/s3.sh start` writes to `framework/.s3.env`, so its tests only run with `--include-ignored`.

use ironwire_files::{DiskConfig, Files, FilesConfig, Saved, Upload, Uploads, download};
use ironwire_test::{TestClient, TestResponse};
use ironwire_web::*;
use std::path::{Path as FsPath, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
const LONG: Duration = Duration::from_secs(60);

/// A folder that is gone with its test.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("ironwire-files-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Dir(dir)
    }

    fn files(&self) -> Files {
        Files::new(FilesConfig::Disk(DiskConfig::new(&self.0, "k".repeat(32)))).unwrap()
    }

    /// The names of all files in it.
    fn names(&self) -> Vec<String> {
        fn add(dir: &FsPath, names: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap().map(Result::unwrap) {
                match entry.file_type().unwrap().is_dir() {
                    true => add(&entry.path(), names),
                    false => names.push(entry.file_name().into_string().unwrap()),
                }
            }
        }
        let mut names = Vec::new();
        add(&self.0, &mut names);
        names
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone)]
struct Place {
    files: Files,
    uploads: Uploads,
}

impl FromRef<Place> for Files {
    fn from_ref(place: &Place) -> Files {
        place.files.clone()
    }
}

impl FromRef<Place> for Uploads {
    fn from_ref(place: &Place) -> Uploads {
        place.uploads.clone()
    }
}

/// Answers with what it has got, one line for each part.
async fn upload(State(files): State<Files>, mut form: Upload) -> Result<String, AppError> {
    let mut all = Vec::new();
    while let Some(part) = form.next().await? {
        let name = part.name().to_string();
        match name.as_str() {
            "skipped" => all.push("skipped".to_string()),
            _ if part.is_file() => all.push(serde_json::to_string(&files.save(part).await?).unwrap()),
            _ => all.push(format!("{name}={}", part.text().await?)),
        }
    }
    Ok(all.join("\n"))
}

fn app(files: Files, uploads: Uploads) -> App {
    Router::new()
        .route("/upload", post(upload).streamed(LONG))
        .route("/whole", post(upload))
        .route("/bytes", post(async |mut form: Upload| -> Result<String, AppError> {
            let part = form.next().await?.ok_or_else(AppError::not_found)?;
            Ok(part.bytes().await?.len().to_string())
        }).streamed(LONG))
        .route("/files", get(download))
        .with_state(Place { files, uploads })
}

fn form(parts: &[(&str, &[u8])]) -> Vec<u8> {
    let mut all = Vec::new();
    for (head, data) in parts {
        all.extend_from_slice(format!("--b0\r\nContent-Disposition: form-data; {head}\r\n\r\n").as_bytes());
        all.extend_from_slice(data);
        all.extend_from_slice(b"\r\n");
    }
    all.extend_from_slice(b"--b0--\r\n");
    all
}

async fn send_to(client: &TestClient, path: &str, body: Vec<u8>) -> (u16, String) {
    let request = client.post(path).header("Content-Type", "multipart/form-data; boundary=b0");
    let answer: TestResponse = request.body(body).send().await;
    (answer.status().as_u16(), answer.text().to_string())
}

async fn send(client: &TestClient, body: Vec<u8>) -> (u16, String) {
    send_to(client, "/upload", body).await
}

fn png(length: usize) -> Vec<u8> {
    // Also what looks like the start of a boundary.
    PNG.iter().copied().chain(b"\r\n--b\r\n-".iter().copied().cycle()).take(length).collect()
}

fn images() -> Uploads {
    Uploads::of(&["image/png", "image/jpeg"])
}

async fn until(what: &str, is_so: impl Fn() -> bool) {
    let start = Instant::now();
    while !is_so() {
        assert!(start.elapsed() < LONG, "{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_form_and_its_files() {
    let dir = Dir::new("form");
    let client = TestClient::new(app(dir.files(), images()));
    let long = png(3_000_000);
    let body = form(&[
        ("name=\"title\"", "Thé\r\n--b".as_bytes()),
        ("name=\"photo\"; filename=\"../../é \\\"1\\\".png\"\r\nContent-Type: text/html", &long),
        ("name=\"skipped\"; filename=\"big\"", &[b'x'; 100_000]),
        ("name=\"none\"; filename=\"\"\r\nContent-Type: application/octet-stream", b""),
        ("name=\"empty\"", b""),
        ("name=\"small\"; filename=\"a.png\"", PNG),
    ]);
    for path in ["/upload", "/whole"] {
        let config = Config { max_body: 4 << 20, access_log: false, ..Config::default() };
        let client = TestClient::with_config(app(dir.files(), images()), config);
        let (status, text) = send_to(&client, path, body.clone()).await;
        assert_eq!(status, 200, "{text}");
        let [title, more, photo, skipped, empty, small] = text.lines().collect::<Vec<_>>()[..] else { panic!("{text}") };
        assert_eq!((title, more, skipped, empty), ("title=Thé", "--b", "skipped", "empty="));
        let photo: Saved = serde_json::from_str(photo).unwrap();
        assert_eq!((photo.name.as_str(), photo.kind.as_str(), photo.size), ("é \"1\".png", "image/png", 3_000_000));
        assert_eq!(std::fs::read(dir.0.join(&photo.key)).unwrap(), long);
        assert!(small.contains("\"size\":16"), "{small}");
    }
    assert_eq!(dir.names().len(), 4);
    assert!(client.get("/files").send().await.status().is_client_error());
}

/// The same bytes in pieces of any length, over one connection that stays open.
#[tokio::test]
async fn cut_anywhere() {
    let dir = Dir::new("cut");
    let client = TestClient::new(app(dir.files(), images()));
    let body = form(&[("name=a", b"\r\n--b\r\n--b"), ("name=\"b\"; filename=\"b\"\r\nX-A: 1", &png(60)), ("name=c", b"")]);
    let mut stream = client.connect();
    for piece in 1..body.len() {
        let head = "POST /upload HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n";
        let head = format!("{head}Content-Type: multipart/form-data; boundary=\"b0\"\r\n\r\n");
        stream.write_all(head.as_bytes()).await.unwrap();
        for bytes in body.chunks(piece) {
            stream.write_all(&[format!("{:x}\r\n", bytes.len()).as_bytes(), bytes, b"\r\n"].concat()).await.unwrap();
        }
        stream.write_all(b"0\r\n\r\n").await.unwrap();
        let mut answer = Vec::new();
        while !answer.ends_with(b"\nc=") {
            let mut part = [0; 1000];
            let count = tokio::time::timeout(LONG, stream.read(&mut part)).await.unwrap().unwrap();
            assert!(count > 0, "{piece}: {}", String::from_utf8_lossy(&answer));
            answer.extend_from_slice(&part[..count]);
        }
        let answer = String::from_utf8(answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 200 ") && !answer.contains("connection: close"), "{piece}: {answer}");
        assert!(answer.contains("\r\n\r\na=\r\n--b\r\n--b\n{") && answer.contains("\"size\":60"), "{piece}: {answer}");
    }
}

#[tokio::test]
async fn limits() {
    let dir = Dir::new("limits");
    let uploads = images().max_file(1000).max_files(2).max_total(4000).max_text(10);
    let client = TestClient::new(app(dir.files(), uploads));
    let file = |length: usize| ("name=a; filename=a", png(length));
    let of = |parts: &[(&'static str, Vec<u8>)]| form(&parts.iter().map(|it| (it.0, &*it.1)).collect::<Vec<_>>());
    let text = |length: usize| ("name=t", vec![b'x'; length]);
    let skipped = |length: usize| ("name=skipped; filename=a", vec![b'x'; length]);
    assert_eq!(send(&client, of(&[file(1000), text(10), file(1000)])).await.0, 200);
    let kept = dir.names().len();
    assert_eq!(kept, 2);
    for (what, body) in [
        ("a file", of(&[file(1001)])),
        ("three files", of(&[skipped(1), skipped(1), skipped(1)])),
        ("a text", of(&[text(11)])),
        ("one that nobody reads", of(&[skipped(1001)])),
        ("a file that nobody has chosen, with bytes", of(&[("name=a; filename=\"\"", vec![1])])),
        ("all together", [vec![b'x'; 3990], of(&[text(1)])].concat()),
    ] {
        let (status, text) = send(&client, body).await;
        assert_eq!(status, 413, "{what}: {text}");
    }
    let many = TestClient::new(app(dir.files(), images()));
    assert_eq!(send(&many, of(&vec![text(1); 100])).await.0, 200);
    assert_eq!(send(&many, of(&vec![text(1); 101])).await.0, 413);
    // Not whole in memory: the server allows less than one.
    let config = Config { max_body: 1000, max_bodies: 1 << 20, access_log: false, ..Config::default() };
    let client = TestClient::with_config(app(dir.files(), images()), config);
    assert_eq!(send(&client, of(&[file(9 << 20)])).await.0, 200);
    let names = || dir.names().len();
    until("what was refused is gone", || names() == kept + 1).await;
}

/// What a handler keeps counts for `MAX_BODIES_BYTES`.
#[tokio::test]
async fn no_more_room() {
    let dir = Dir::new("room");
    let config = Config { max_body: 1000, max_bodies: 300 << 10, access_log: false, ..Config::default() };
    let client = TestClient::with_config(app(dir.files(), images()), config);
    let file = |length: usize| form(&[("name=a; filename=a", &png(length))]);
    assert_eq!(send_to(&client, "/bytes", file(100 << 10)).await, (200, (100 << 10).to_string()));
    for path in ["/bytes", "/upload"] {
        assert_eq!(send_to(&client, path, file(900 << 10)).await.0, 503, "{path}");
    }
    until("nothing is left", || dir.names().is_empty()).await;
    assert_eq!(send_to(&client, "/bytes", file(100 << 10)).await.0, 200);
}

/// Gives a piece each time that so much time is over, and counts them.
struct Drops {
    piece: &'static [u8],
    wait: Duration,
    sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    given: Arc<AtomicUsize>,
}

impl http_body::Body for Drops {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        let wait = self.wait;
        let sleep = self.sleep.get_or_insert_with(|| Box::pin(tokio::time::sleep(wait)));
        std::task::ready!(sleep.as_mut().poll(cx));
        self.sleep = None;
        let piece = match self.given.fetch_add(1, Ordering::SeqCst) {
            0 => b"--b0\r\nContent-Disposition: form-data; name=a; filename=a\r\n",
            _ => self.piece,
        };
        Poll::Ready(Some(Ok(http_body::Frame::data(Bytes::from_static(piece)))))
    }
}

/// The error of a form that never ends, and after how many pieces it comes.
async fn endless(piece: &'static [u8], wait: Duration) -> (u16, usize) {
    let given = Arc::new(AtomicUsize::new(0));
    let mut request = Request::new(Body::new(Drops { piece, wait, sleep: None, given: given.clone() }));
    request.headers_mut().insert("content-type", "multipart/form-data; boundary=b0".parse().unwrap());
    let mut form = Upload::from_request(&mut request, &Uploads::of_any_kind()).await.unwrap();
    let error = match form.next().await {
        Ok(part) => part.unwrap().bytes().await.unwrap_err(),
        Err(error) => error,
    };
    (error.status().as_u16(), given.load(Ordering::SeqCst))
}

/// A form in single bytes. How long it takes does not depend on how long its lines are.
#[tokio::test]
async fn single_bytes() {
    struct Single(Bytes);
    impl http_body::Body for Single {
        type Data = Bytes;
        type Error = std::convert::Infallible;

        fn poll_frame(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
            let is_over = self.0.is_empty();
            Poll::Ready((!is_over).then(|| Ok(http_body::Frame::data(self.0.split_to(1)))))
        }
    }
    let read = async |head: &str, data: usize| {
        let head = format!("name=a\r\n{head}X-B: 1");
        let mut request = Request::new(Body::new(Single(form(&[(&*head, &vec![b'y'; data])]).into())));
        request.headers_mut().insert("content-type", "multipart/form-data; boundary=b0".parse().unwrap());
        let start = Instant::now();
        let mut form = Upload::from_request(&mut request, &Uploads::of_any_kind().max_text(1 << 20)).await.unwrap();
        assert_eq!(form.next().await.unwrap().unwrap().text().await.unwrap().len(), data);
        assert!(form.next().await.unwrap().is_none());
        start.elapsed()
    };
    // 150 KB each time: as 18 lines of a head, or as data. A name takes the longest to read.
    let lines = format!("{}: 1\r\n", "x".repeat(8000)).repeat(18);
    read("", 1000).await;
    let (long, short) = (read(&lines, 0).await, read("", lines.len()).await);
    assert!(long < 2 * short + Duration::from_millis(20), "{long:?}, and {short:?} as data");
}

/// The time here is not real.
#[tokio::test(start_paused = true)]
async fn slow_or_without_end() {
    let second = Duration::from_secs(1);
    // A field that never ends is not kept until the whole form is too long.
    let (status, pieces) = endless(&[b'x'; 1000], Duration::ZERO).await;
    assert!(status == 400 && pieces < 12, "{status} after {pieces}");
    // 100 bytes each second are too few, and nothing for 30 seconds is too.
    let (status, pieces) = endless(b"\r\n\r\n", second).await;
    assert!(status == 408 && (30..33).contains(&pieces), "{status} after {pieces}");
    assert_eq!(endless(b"\r\n", 31 * second).await, (408, 0));
    // 2 KiB are enough, until it is too long.
    let long: &[u8] = &[b"\r\n\r\n".as_slice(), &[b'x'; 2044]].concat().leak()[..];
    assert_eq!(endless(long, second).await.0, 413);
}

#[tokio::test]
async fn what_a_file_is() {
    let dir = Dir::new("kind");
    let file = |data: &[u8]| form(&[("name=a; filename=\"a.png\"\r\nContent-Type: image/png", data)]);
    let client = TestClient::new(app(dir.files(), images()));
    for bad in [&b"<html><script>alert(1)</script>"[..], b"GIF89a", b"", b"hello", b"\x7fELF"] {
        let (status, text) = send(&client, file(bad)).await;
        assert_eq!(status, 415, "{text}");
        assert!(text.contains("image/png, image/jpeg"), "{text}");
    }
    assert_eq!(dir.names().len(), 0);
    let any = TestClient::new(app(dir.files(), Uploads::of_any_kind()));
    for (data, kind) in [(&b"hello"[..], "application/octet-stream"), (b"", "application/octet-stream"), (PNG, "image/png")] {
        let (status, text) = send(&any, file(data)).await;
        assert_eq!((status, serde_json::from_str::<Saved>(&text).unwrap().kind.as_str()), (200, kind));
    }
}

#[tokio::test]
async fn what_is_no_form() {
    let dir = Dir::new("invalid");
    let client = TestClient::new(app(dir.files(), Uploads::of_any_kind()));
    for (what, body) in [
        ("nothing", ""),
        ("no boundary", "hello"),
        ("no end", "--b0\r\nContent-Disposition: form-data; name=a\r\n\r\nabc"),
        ("no end of a boundary", "--b0\r\nContent-Disposition: form-data; name=a\r\n\r\nabc\r\n--b0"),
        ("no head", "--b0\r\n\r\nabc\r\n--b0--\r\n"),
        ("no name", "--b0\r\nContent-Disposition: form-data\r\n\r\nabc\r\n--b0--\r\n"),
        ("two names", "--b0\r\nContent-Disposition: form-data; name=a\r\nContent-Disposition: form-data; name=b\r\n\r\n\r\n--b0--"),
        ("a line that is no field", "--b0\r\nContent-Disposition form-data; name=a\r\n\r\nabc\r\n--b0--\r\n"),
        ("another boundary", "--b01\r\nContent-Disposition: form-data; name=a\r\n\r\nabc\r\n--b0--\r\n"),
    ] {
        assert_eq!(send(&client, body.into()).await.0, 400, "{what}");
    }
    for head in ["X-A: 1\r\n".repeat(30), format!("X-A: {}\r\n", "x".repeat(20_000))] {
        let body = format!("--b0\r\n{head}Content-Disposition: form-data; name=a\r\n\r\nabc\r\n--b0--\r\n");
        assert_eq!(send(&client, body.into()).await.0, 400);
    }
    assert_eq!(client.post("/upload").json(&1).send().await.status(), 415);
}

/// A client that goes away in the middle of a file.
#[tokio::test]
async fn half_a_file() {
    let dir = Dir::new("half");
    let client = TestClient::new(app(dir.files(), images()));
    let mut stream = client.connect();
    let head = "POST /upload HTTP/1.1\r\nHost: a\r\nContent-Length: 9000000\r\nContent-Type: multipart/form-data; boundary=b0";
    let part = "--b0\r\nContent-Disposition: form-data; name=a; filename=a\r\n\r\n";
    stream.write_all(format!("{head}\r\n\r\n{part}").as_bytes()).await.unwrap();
    stream.write_all(&png(2_000_000)).await.unwrap();
    until("it is being written", || dir.names().iter().any(|it| it.contains('#'))).await;
    drop(stream);
    until("it is gone", || dir.names().is_empty()).await;
}

#[tokio::test]
async fn links() {
    let dir = Dir::new("links");
    let files = dir.files();
    let client = TestClient::new(app(files.folder("shop-1"), images()));
    let (_, text) = send(&client, form(&[("name=a; filename=\"é%22;&.png\"", PNG)])).await;
    let saved: Saved = serde_json::from_str(&text).unwrap();
    assert!(saved.key.starts_with("shop-1/") && saved.key.len() == 7 + 32, "{}", saved.key);
    let link = files.link(&saved, LONG).await.unwrap();
    let answer = client.get(&link).send().await;
    assert_eq!((answer.status().as_u16(), answer.body()), (200, PNG));
    assert_eq!(answer.header("content-type"), "image/png");
    assert_eq!(answer.header("x-content-type-options"), "nosniff");
    assert_eq!(answer.header("content-security-policy"), "default-src 'none'; sandbox");
    let name = "attachment; filename=\"__;&.png\"; filename*=UTF-8''%C3%A9%22%3B%26.png";
    assert_eq!(answer.header("content-disposition"), name);
    // No part of a link can be changed.
    let other = Saved { key: saved.key.replace("shop-1", "shop-2"), ..saved.clone() };
    for (from, to) in [
        ("shop-1", "shop-2"),
        ("kind=image%2Fpng", "kind=text%2Fhtml"),
        ("name=%C3%A9", "name=x"),
        ("until=", "until=9"),
        ("signature=", "signature=00"),
        ("signature=", "signature=%C3%A9&x="),
    ] {
        assert!(link.contains(from), "{link}");
        assert_eq!(client.get(&link.replace(from, to)).send().await.status(), 403, "{from}");
    }
    // Only to read it.
    for request in [client.put(&link), client.delete(&link), client.post(&link)] {
        assert_eq!(request.send().await.status(), 405);
    }
    let mut last = link.clone();
    let digit = last.pop().unwrap();
    last.push(if digit == '0' { '1' } else { '0' });
    assert_eq!(client.get(&last).send().await.status(), 403);
    let other_key = Files::new(FilesConfig::Disk(DiskConfig::new(&dir.0, "x".repeat(32)))).unwrap();
    assert_eq!(client.get(&other_key.link(&saved, LONG).await.unwrap()).send().await.status(), 403);
    let brief = files.link(&saved, Duration::from_secs(1)).await.unwrap();
    assert_eq!(client.get(&brief).send().await.status(), 200);
    tokio::time::sleep(Duration::from_millis(2100)).await;
    assert_eq!(client.get(&brief).send().await.status(), 403);
    assert!(files.link(&saved, Duration::from_secs(8 * 86400)).await.is_err());
    // A file that is not there, and one of somebody else.
    let away = files.link(&other, LONG).await.unwrap();
    assert_eq!(client.get(&away).send().await.status(), 404);
}

async fn status(result: Result<Response, AppError>) -> u16 {
    result.map_or_else(|it| it.status(), |it| it.status()).as_u16()
}

async fn folders_and_removal(files: Files) {
    let (one, two) = (files.folder("one"), files.folder("two"));
    let client = TestClient::new(app(one.clone(), images()));
    let mut saved = Vec::new();
    for _ in 0..3 {
        let (_, text) = send(&client, form(&[("name=a; filename=a", PNG)])).await;
        saved.push(serde_json::from_str::<Saved>(&text).unwrap());
    }
    assert_eq!(status(one.open(&saved[0]).await).await, 200);
    // Each has only its own.
    assert_eq!(status(two.open(&saved[0]).await).await, 404);
    assert_eq!(two.link(&saved[0], LONG).await.unwrap_err().status(), 404);
    assert_eq!(two.remove(&saved[0].key).await.unwrap_err().status(), 404);
    for key in ["one/../two/a", "../a", "one/a#1", "/one/a", "one//a", "one/", "one/%2e%2e/a"] {
        let file = Saved { key: key.into(), ..saved[0].clone() };
        assert_eq!(status(one.open(&file).await).await, 404, "{key}");
    }
    let known = async |keys: &[String]| {
        assert!(keys.iter().all(|it| it.contains("one/")));
        Ok(keys.iter().filter(|it| **it == saved[0].key).cloned().collect())
    };
    assert_eq!(one.sweep(LONG, known).await.unwrap(), 0, "they are young");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let nothing = async |_: &[String]| Ok(Vec::new());
    assert_eq!(two.sweep(Duration::ZERO, nothing).await.unwrap(), 0, "it has none");
    let fails = async |_: &[String]| Err(AppError::internal("the database is away"));
    assert!(one.sweep(Duration::ZERO, fails).await.is_err());
    assert_eq!(one.sweep(Duration::ZERO, known).await.unwrap(), 2);
    assert_eq!(status(one.open(&saved[0]).await).await, 200);
    assert_eq!(status(one.open(&saved[1]).await).await, 404);
    for _ in 0..2 {
        one.remove(&saved[0].key).await.unwrap();
    }
    assert_eq!(status(one.open(&saved[0]).await).await, 404);
}

#[tokio::test]
async fn folders_on_a_disk() {
    let dir = Dir::new("folders");
    folders_and_removal(dir.files()).await;
    assert!(dir.names().is_empty());
}

/// What a killed process was writing goes once it is old. What was not made here stays, wherever it is, and ends
/// nothing: neither does a file that cannot be removed, nor a folder that cannot be read.
#[cfg(unix)]
#[tokio::test]
async fn files_of_others() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Dir::new("others");
    let ours = |it: u8| format!("{it:032x}");
    let foreign = [
        "Thumbs.db", ".DS_Store", "README.txt", "one/README.txt", "abc", "abc#1", "é#1", "a#b.txt",
        // As long as ours, or with their beginning, or in a folder that is not ours.
        &"F".repeat(32), &"0".repeat(33), &"g".repeat(32), &format!("{}#1.txt", ours(1)), &format!("{}.png", ours(1)),
        &format!("Holidays/{}", ours(1)), &format!("lost+found/{}#1", ours(1)),
    ].map(String::from);
    let of_us = [ours(2), format!("one/{}", ours(3)), format!("one/two/{}", ours(4))];
    let unfinished = [format!("{}#1", ours(5)), format!("one/{}#12", ours(6))];
    for folder in ["one/two", "Holidays", "lost+found", "closed", "fixed"] {
        std::fs::create_dir_all(dir.0.join(folder)).unwrap();
    }
    let fixed = format!("fixed/{}", ours(7));
    for name in foreign.iter().chain(&of_us).chain(&unfinished).chain([&fixed]) {
        std::fs::write(dir.0.join(name), "half").unwrap();
    }
    let mode = |name: &str, mode| std::fs::set_permissions(dir.0.join(name), PermissionsExt::from_mode(mode)).unwrap();
    // For root these two are as all others.
    mode("closed", 0);
    mode("fixed", 0o500);
    let is_root = std::fs::read_dir(dir.0.join("closed")).is_ok();
    let asked = std::sync::Mutex::new(Vec::new());
    let known = async |keys: &[String]| {
        asked.lock().unwrap().extend_from_slice(keys);
        Ok(vec![of_us[1].clone()])
    };
    let files = dir.files();
    assert_eq!(files.sweep(LONG, known).await.unwrap(), 0);
    assert!(asked.lock().unwrap().is_empty(), "they are young");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(files.sweep(Duration::ZERO, known).await.unwrap(), 2 + u64::from(is_root));
    mode("closed", 0o700);
    mode("fixed", 0o700);
    let mut asked = asked.into_inner().unwrap();
    asked.sort();
    let mut all = [&of_us[..], std::slice::from_ref(&fixed)].concat();
    all.sort();
    assert_eq!(asked, all);
    for name in foreign.iter().chain([&of_us[1]]) {
        assert!(dir.0.join(name).exists(), "{name}");
    }
    for name in unfinished.iter().chain([&of_us[0], &of_us[2]]) {
        assert!(!dir.0.join(name).exists(), "{name}");
    }
    // It is there still, for the next time.
    assert_eq!(files.sweep(Duration::ZERO, known_of(&of_us[1])).await.unwrap(), u64::from(!is_root));
    // A folder that is not there any more, such as one that is not mounted.
    std::fs::remove_dir_all(&dir.0).unwrap();
    assert_eq!(files.sweep(Duration::ZERO, known_of("")).await.unwrap(), 0);
}

fn known_of(key: &str) -> impl AsyncFn(&[String]) -> Result<Vec<String>, AppError> {
    async move |_| Ok(vec![key.to_string()])
}

#[test]
fn names_of_folders() {
    let dir = Dir::new("names");
    for bad in ["", "..", "a/b", "A", "é", "a.b"] {
        assert!(std::panic::catch_unwind(|| dir.files().folder(bad)).is_err(), "{bad:?}");
    }
}

fn s3() -> Files {
    let files = Files::new(FilesConfig::from_env().expect("scripts/s3.sh start")).unwrap();
    files.folder(&format!("test-{}", std::process::id()))
}

#[tokio::test]
#[ignore = "needs scripts/s3.sh start"]
async fn a_real_s3() {
    let files = s3();
    files.check().await.unwrap();
    let client = TestClient::new(app(files.folder("a"), images().max_file(20 << 20)));
    // Shorter than one part of S3, exactly one, and more.
    for length in [16, 5 << 20, (12 << 20) + 1] {
        let data = png(length);
        let (status, text) = send(&client, form(&[("name=a; filename=\"é 1.png\"", &data)])).await;
        assert_eq!(status, 200, "{text}");
        let saved: Saved = serde_json::from_str(&text).unwrap();
        assert_eq!(saved.size, length as u64);
        // Its link leads to the store.
        let link = files.link(&saved, LONG).await.unwrap();
        let (head, body) = fetch(&link).await;
        assert!(head.starts_with("http/1.1 200 ") && body == data, "{head}");
        assert!(head.contains("content-type: image/png\r\n"), "{head}");
        assert!(head.contains("attachment; filename=\"_ 1.png\"; filename*=utf-8''%c3%a9%201.png"), "{head}");
        for (from, to) in [("image%2Fpng", "text%2Fhtml"), ("X-Amz-Expires=60", "X-Amz-Expires=600"), ("X-Amz-Signature=", "X-Amz-Signature=0")] {
            assert!(link.contains(from), "{link}");
            assert!(fetch(&link.replace(from, to)).await.0.starts_with("http/1.1 403 "), "{from}");
        }
        // It is for this file, and only to read it.
        let other = saved.key.replace("/a/", "/b/");
        for link in [link.replace(&saved.key, &other), link.replace(&saved.key, "")] {
            assert!(fetch(&link).await.0.starts_with("http/1.1 403 "), "{link}");
        }
        for method in ["PUT", "DELETE"] {
            assert!(ask(method, &link).await.0.starts_with("http/1.1 403 "), "{method}");
        }
        assert_eq!(fetch(&link).await.1, data);
        let answer = files.open(&saved).await.unwrap();
        assert_eq!(answer.headers()["content-length"], length.to_string());
    }
    // One that is refused in the middle leaves nothing.
    let client = TestClient::new(app(files.folder("b"), images()));
    assert_eq!(send(&client, form(&[("name=a; filename=a", &png(11 << 20))])).await.0, 413);
    assert_eq!(files.folder("b").sweep(Duration::ZERO, async |_| Ok(Vec::new())).await.unwrap(), 0);
}

#[tokio::test]
#[ignore = "needs scripts/s3.sh start"]
async fn folders_in_a_real_s3() {
    folders_and_removal(s3().folder("folders")).await;
}

/// What is not from here, and what a killed process has left.
#[tokio::test]
#[ignore = "needs scripts/s3.sh start"]
async fn a_bucket_of_others() {
    use object_store::{MultipartUpload, ObjectStoreExt, path::Path};
    let FilesConfig::S3(config) = FilesConfig::from_env().expect("scripts/s3.sh start") else { panic!("scripts/s3.sh start") };
    let store = object_store::aws::AmazonS3Builder::new()
        .with_bucket_name(&config.bucket)
        .with_region(&config.region)
        .with_access_key_id(&config.access_key)
        .with_secret_access_key(&config.secret_key)
        .with_endpoint(config.endpoint.clone().expect("not Amazon"))
        .with_client_options(object_store::ClientOptions::new().with_allow_http(true))
        .build()
        .unwrap();
    let folder = format!("others-{}", std::process::id());
    let files = Files::new(FilesConfig::S3(config)).unwrap().folder(&folder);
    let place = |name: &str| Path::from(format!("{folder}/{name}"));
    let ours = format!("{:032x}", 7);
    let foreign = [".DS_Store", "README.txt", "Holidays/a.png", &format!("{ours}.png")].map(place);
    for name in foreign.iter().chain([&place(&ours)]) {
        store.put(name, Bytes::from_static(b"x").into()).await.unwrap();
    }
    // As `save` does it. Nobody ends it.
    let half = place(&format!("{:032x}", 8));
    let mut upload = store.put_multipart(&half).await.unwrap();
    upload.put_part(png(5 << 20).into()).await.unwrap();
    std::mem::forget(upload);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(files.sweep(Duration::ZERO, async |keys| {
        assert_eq!(keys, [format!("{folder}/{ours}")]);
        Ok(Vec::new())
    }).await.unwrap(), 1);
    assert_eq!(files.sweep(Duration::ZERO, async |keys| panic!("{keys:?}")).await.unwrap(), 0);
    for name in &foreign {
        store.delete(name).await.unwrap();
    }
    // No half of a file can be read.
    assert!(matches!(store.head(&half).await, Err(object_store::Error::NotFound { .. })));
}

/// A bucket as Amazon has it, with names that the store of the other tests changes: any text, in the order of its bytes.
struct Bucket {
    names: Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
    asked: Arc<AtomicUsize>,
    begins_anywhere: Arc<AtomicBool>,
    files: Files,
}

async fn bucket(names: impl IntoIterator<Item = String>) -> Bucket {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = ironwire_files::S3Config::new("b", "a", "s");
    config.endpoint = Some(format!("http://{}", listener.local_addr().unwrap()));
    let files = Files::new(FilesConfig::S3(config)).unwrap();
    let bucket = Bucket { names: Arc::new(std::sync::Mutex::new(names.into_iter().collect())), asked: Arc::default(), begins_anywhere: Arc::new(true.into()), files };
    let (names, asked, begins_anywhere) = (bucket.names.clone(), bucket.asked.clone(), bucket.begins_anywhere.clone());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = Vec::new();
            let mut part = [0; 4096];
            // The body, if there is one, is short and ends with this.
            while !request.ends_with(b"\r\n\r\n") && !request.ends_with(b"</Delete>") {
                match stream.read(&mut part).await.unwrap_or_default() {
                    0 => break,
                    count => request.extend_from_slice(&part[..count]),
                }
                if request.starts_with(b"POST") && request.ends_with(b"\r\n\r\n") {
                    request.extend_from_slice(b" ");
                }
            }
            let request = String::from_utf8(request).unwrap();
            let line = request.lines().next().unwrap_or_default().to_string();
            let query = line.split(['?', ' ']).nth(2).unwrap_or_default().to_string();
            let of = |name: &str| {
                let value = query.split('&').find_map(|it| it.strip_prefix(&format!("{name}=")))?;
                Some(value.replace("%2F", "/").replace("%23", "#").replace('+', " "))
            };
            let body = match names.lock().unwrap() {
                names if line.starts_with("GET") => {
                    asked.fetch_add(1, Ordering::SeqCst);
                    // The token is the last name of the page before.
                    let after = of("continuation-token").or_else(|| of("start-after").filter(|_| begins_anywhere.load(Ordering::SeqCst))).unwrap_or_default();
                    let prefix = of("prefix").unwrap_or_default();
                    let most: usize = of("max-keys").map_or(1000, |it| it.parse().unwrap());
                    let found: Vec<_> = names.iter().filter(|it| **it > after && it.starts_with(&prefix)).collect();
                    let more = match found.get(most) {
                        Some(_) => format!("<NextContinuationToken>{}</NextContinuationToken>", found[most - 1]),
                        None => String::new(),
                    };
                    let one = |it: &&String| format!("<Contents><Key>{it}</Key><Size>1</Size><LastModified>2020-01-01T00:00:00Z</LastModified></Contents>");
                    let found: String = found.iter().take(most).map(one).collect();
                    format!("<ListBucketResult>{found}{more}</ListBucketResult>")
                }
                mut names if line.starts_with("POST") => {
                    let keys = request.split("<Key>").skip(1).map(|it| it.split("</Key>").next().unwrap().to_string());
                    let gone: String = keys.map(|it| { names.remove(&it); format!("<Deleted><Key>{it}</Key></Deleted>") }).collect();
                    format!("<DeleteResult>{gone}</DeleteResult>")
                }
                mut names => {
                    names.remove(line.split([' ', '?']).nth(1).unwrap().trim_start_matches("/b/"));
                    String::new()
                }
            };
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(format!("{head}{body}").as_bytes()).await;
        }
    });
    bucket
}

/// Names that no file can have here, wherever they are in the list, and many of them.
#[tokio::test]
async fn names_that_are_none() {
    let ours: Vec<String> = (0..2500u128).map(|it| format!("{:032x}", it << 116)).collect();
    let foreign = ["/zz", "/zz/", "!//b", "-//b", "-", "//b", "a//b", "a//b/", "a///", "0//x", "00/../x", "./x", "e/", "e//", "f//", "zz//z", "~/x", "folder/", "folder//"];
    let many = (0..300).map(|it| format!("{:03x}5//{it}", it * 7));
    let foreign: std::collections::BTreeSet<_> = foreign.iter().map(|it| it.to_string()).chain(many).chain((0..1000).map(|it| format!("zz//{it}"))).collect();
    let deep = [format!("folder/{:032x}", 1), format!("folder/-a/{:032x}", 1), format!("folder/z//{:032x}", 1), format!("folder//{:032x}", 1)];
    let bucket = bucket(ours.iter().chain(&foreign).chain(&deep).cloned()).await;
    let seen = std::sync::Mutex::new(Vec::new());
    let known = async |keys: &[String]| {
        seen.lock().unwrap().extend_from_slice(keys);
        Ok(vec![ours[7].clone(), ours[2499].clone()])
    };
    // Only what is in the folder.
    assert_eq!(bucket.files.folder("folder").sweep(LONG, async |_| Ok(Vec::new())).await.unwrap(), 2);
    assert!(deep[..2].iter().all(|it| !bucket.names.lock().unwrap().contains(it)));
    assert_eq!(bucket.files.sweep(LONG, known).await.unwrap(), 2498);
    let mut seen = seen.into_inner().unwrap();
    seen.sort();
    assert_eq!(seen, ours, "each once");
    let left = foreign.iter().chain(&deep[2..]).chain([&ours[7], &ours[2499]]).cloned().collect();
    assert_eq!(*bucket.names.lock().unwrap(), left);
    let asked = bucket.asked.load(Ordering::SeqCst);
    assert!(asked < 2000, "{asked}");
    // Without a name in the way, no more than it has pages.
    let plain = self::bucket(ours.iter().cloned()).await;
    assert_eq!(plain.files.sweep(LONG, async |keys| Ok(keys.to_vec())).await.unwrap(), 0);
    assert_eq!(plain.asked.load(Ordering::SeqCst), 4);
    // A store that always begins at the front: an error, and no search without end.
    plain.names.lock().unwrap().insert("5//x".into());
    plain.begins_anywhere.store(false, Ordering::SeqCst);
    let end = tokio::time::timeout(Duration::from_secs(20), plain.files.sweep(LONG, async |keys| Ok(keys.to_vec()))).await;
    assert!(end.unwrap().is_err());
}

#[tokio::test]
async fn a_store_that_is_away() {
    let mut config = ironwire_files::S3Config::new("b", "hunter2-access", "hunter2-secret");
    (config.endpoint, config.timeout) = (Some("http://127.0.0.1:9".into()), Duration::from_secs(1));
    let files = Files::new(FilesConfig::S3(config)).unwrap();
    let error = files.check().await.unwrap_err();
    let (short, long) = (error.to_string(), format!("{error:?}"));
    assert!(!short.contains("hunter2") && !long.contains("hunter2"), "{long}");
    let client = TestClient::new(app(files, images()));
    let (status, text) = send(&client, form(&[("name=a; filename=a", PNG)])).await;
    assert_eq!(status, 503);
    assert!(!text.contains("127.0.0.1"), "{text}");
}

/// The head in lower case, and the body.
async fn fetch(link: &str) -> (String, Vec<u8>) {
    ask("GET", link).await
}

async fn ask(method: &str, link: &str) -> (String, Vec<u8>) {
    let (host, path) = link.strip_prefix("http://").unwrap().split_once('/').unwrap();
    let mut stream = tokio::net::TcpStream::connect(host).await.unwrap();
    let request = format!("{method} /{path} HTTP/1.1\r\nHost: {host}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut all = Vec::new();
    tokio::time::timeout(LONG, stream.read_to_end(&mut all)).await.unwrap().unwrap();
    let at = all.windows(4).position(|it| it == b"\r\n\r\n").unwrap() + 4;
    (String::from_utf8(all[..at].to_vec()).unwrap().to_lowercase(), all[at..].to_vec())
}
