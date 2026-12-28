use ironwire_board::{Board, List, Watching};
use ironwire_manage::{Health, Manage, ManageConfig, Running};
use ironwire_test::TestClient;
use ironwire_web::BoxError;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const SOON: Duration = Duration::from_millis(50);

/// A folder with these files, until it is dropped.
struct Folder(PathBuf);

impl Folder {
    fn new(files: &[(&str, &str)]) -> Folder {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("ironwire-board-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst));
        let folder = Folder(std::env::temp_dir().join(name));
        std::fs::create_dir(&folder.0).unwrap();
        for (name, text) in files {
            std::fs::write(folder.0.join(name), text).unwrap();
        }
        folder
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn read(list: &Value) -> std::io::Result<List> {
    let folder = Folder::new(&[
        ("list.json", &list.to_string()),
        ("token", &format!("{TOKEN}\n")),
        ("odd", "a\nb"),
        ("empty", "\n"),
        ("word", "Bearer\n"),
    ]);
    List::read(folder.0.join("list.json"))
}

fn show(list: Value) -> (TestClient, Watching) {
    let board = Board::new(read(&list).unwrap()).unwrap();
    (TestClient::new(board.app(None).unwrap()), board.watch(SOON))
}

async fn page(client: &TestClient) -> String {
    let page = client.get("/").header("Host", "localhost").send().await;
    assert_eq!(page.status(), 200);
    page.text().to_string()
}

/// The page once it has this in it.
async fn until(client: &TestClient, text: &str) -> String {
    for _ in 0..200 {
        let page = page(client).await;
        if page.contains(text) {
            return page;
        }
        tokio::time::sleep(SOON).await;
    }
    panic!("no {text:?} in {}", page(client).await);
}

async fn shop(health: Health, token: Option<&str>) -> (Running, String) {
    let config = ManageConfig { address: ([127, 0, 0, 1], 0).into(), token: token.map(Into::into) };
    let running = Manage::new("shop", "1.2.3").info("commit", "abc").health(health).start(config).await.unwrap();
    let address = format!("http://{}", running.address());
    (running, address)
}

async fn fine() -> Result<(), BoxError> {
    Ok(())
}

async fn fails() -> Result<(), BoxError> {
    Err("secret of the cause".into())
}

/// Something that answers each request with this, and what it was asked.
async fn stranger(answer: String) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let all = asked.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let (answer, all) = (answer.clone(), all.clone());
            tokio::spawn(async move {
                let mut head = vec![0; 4096];
                let length = socket.read(&mut head).await.unwrap_or(0);
                all.lock().unwrap().push(String::from_utf8_lossy(&head[..length]).into_owned());
                let _ = socket.write_all(answer.as_bytes()).await;
            });
        }
    });
    (address, asked)
}

fn ok(body: &Value) -> String {
    let body = body.to_string();
    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
}

#[tokio::test]
async fn it_shows_how_they_are() {
    let (good, good_at) = shop(Health::new().check("database", fine), None).await;
    let (_weak, weak_at) = shop(Health::new().check("database", fine).optional("mail", fails), None).await;
    let (_bad, bad_at) = shop(Health::new().check("database", fails), None).await;
    let (client, _watching) = show(json!({
        "grafana": "https://grafana.example/base/",
        "applications": [
            { "name": "shop", "addresses": [good_at] },
            { "name": "weak & co", "addresses": [weak_at] },
            { "name": "bad", "addresses": [bad_at] },
            { "name": "nobody", "addresses": ["http://127.0.0.1:1"] },
        ],
    }));
    for text in ["✓ Healthy", "! Works, not all is there", "✕ Not healthy", "✕ No answer", "It cannot be reached."]
    {
        until(&client, text).await;
    }
    let page = page(&client).await;
    assert!(page.contains("3 of 4 need a look.") && page.contains("version 1.2.3") && page.contains("<dd>abc</dd>"));
    assert!(page.contains("! missing, and it goes on without") && !page.contains("secret of the cause"), "{page}");
    assert!(
        page.contains("href=\"https://grafana.example/base/d/ironwire-overview?var-job=weak%20%26%20co\""),
        "{page}"
    );
    // The worst first, of the checks too.
    let weak = &page[page.find("weak &#38; co").unwrap()..];
    assert!(weak.find("<td>mail</td>") < weak.find("<td>database</td>"));
    let at = |name: &str| page.find(&format!("<h2>{name}")).unwrap();
    assert!(at("nobody") < at("bad") && at("bad") < at("weak") && at("weak") < at("shop"));
    // The one that is weak calls itself something else.
    assert!(page.contains("It calls itself “shop”"));

    good.stop().await;
    let page = until(&client, "What follows is from before.").await;
    assert!(page.contains("4 of 4 need a look.") && page.contains("<td>database</td>"), "{page}");
}

#[tokio::test]
async fn it_sends_the_token_only_where_it_belongs() {
    let (_shop, address) = shop(Health::new(), Some(TOKEN)).await;
    let (other, asked) = stranger(ok(&json!({ "ok": true, "checks": [] }))).await;
    let (client, _watching) = show(json!({ "applications": [
        { "name": "shop", "addresses": [address], "token_file": "token" },
        { "name": "other", "addresses": [other] },
    ] }));
    until(&client, "version 1.2.3").await;
    until(&client, "2 in all, none with a problem that is known.").await;
    let asked = asked.lock().unwrap().clone();
    assert!(!asked.is_empty() && asked.iter().all(|it| !it.to_lowercase().contains("authorization")), "{asked:?}");

    let (_shop, address) = shop(Health::new(), Some(TOKEN)).await;
    let (client, _watching) = show(json!({ "applications": [{ "name": "shop", "addresses": [address] }] }));
    until(&client, "It wants another token.").await;
}

#[tokio::test]
async fn it_asks_no_other_address() {
    let (secret, asked_secret) = stranger(ok(&json!({ "ok": true, "checks": [] }))).await;
    let redirect =
        format!("HTTP/1.1 302 Found\r\nLocation: {secret}/health\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let (address, asked) = stranger(redirect).await;
    let (client, _watching) = show(json!({ "applications": [
        { "name": "sly", "addresses": [address], "token_file": "token" }
    ] }));
    until(&client, "It is no ironwire-manage.").await;
    // Nothing in a request for the page is an address.
    for path in [format!("/?url={secret}"), format!("/{secret}/health"), "/health?x".into()] {
        client.get(&path).header("Host", "localhost").header("X-Forwarded-Host", &secret).send().await;
    }
    tokio::time::sleep(4 * SOON).await;
    assert_eq!(asked_secret.lock().unwrap().len(), 0);
    let asked = asked.lock().unwrap();
    assert!(asked.iter().all(|it| it.starts_with("GET /health HTTP/1.1\r\n")), "{asked:?}");
}

#[tokio::test]
async fn what_it_hears_stays_text() {
    let evil = "<script>alert(1)</script>\"'\u{202e}";
    let answer = json!({
        // `/health` and `/info` get the same: each reads what it knows.
        "ok": true, "checks": [{ "name": evil, "ok": false, "needed": false, "milliseconds": 1 }],
    });
    let (health, _) = stranger(ok(&answer)).await;
    let info = json!({ "name": evil, "version": evil, "uptime_seconds": evil, evil: evil, "long": "x".repeat(5000) });
    let both = info_too(ok(&answer), ok(&info)).await;
    let (long, _) = stranger(ok(&json!({ "ok": true, "checks": [], "more": "x".repeat(70_000) }))).await;
    let (odd, _) = stranger("nonsense\r\n\r\n".into()).await;
    let (other, _) = stranger(ok(&json!([1]))).await;
    let (client, _watching) = show(json!({ "applications": [
        { "name": "a", "addresses": [health, both] },
        { "name": "long", "addresses": [long] },
        { "name": "odd", "addresses": [odd] },
        { "name": "other", "addresses": [other] },
    ] }));
    until(&client, "It says too much.").await;
    until(&client, "It breaks off, or does not speak HTTP.").await;
    until(&client, "It is no ironwire-manage.").await;
    let page = until(&client, "It calls itself").await;
    assert!(page.contains("alert(1)") && !page.contains("<script") && !page.contains('\u{202e}'), "{page}");
    assert!(page.contains(&format!("{}…", "x".repeat(100))) && !page.contains(&"x".repeat(101)));

    let answer = client.get("/").header("Host", "localhost").send().await;
    assert!(answer.header("content-security-policy").starts_with("default-src 'self'"));
    assert_eq!((answer.header("cache-control"), answer.header("refresh")), ("no-store", "30"));
}

async fn info_too(health: String, info: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut head = vec![0; 4096];
            let length = socket.read(&mut head).await.unwrap_or(0);
            let answer = if head[..length].starts_with(b"GET /info ") { &info } else { &health };
            let _ = socket.write_all(answer.as_bytes()).await;
        }
    });
    address
}

/// A version of before is not the one of now.
#[tokio::test]
async fn it_does_not_show_what_is_no_longer_said() {
    let fine = ok(&json!({ "ok": true, "checks": [] }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut infos = 0;
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut head = vec![0; 4096];
            let length = socket.read(&mut head).await.unwrap_or(0);
            let is_info = head[..length].starts_with(b"GET /info ");
            infos += u32::from(is_info);
            let info = ok(&json!({ "version": "7.7.7" }));
            let answer = if !is_info {
                &fine
            } else if infos <= 5 {
                &info
            } else {
                "HTTP/1.1 500 No\r\nContent-Length: 0\r\n\r\n"
            };
            let _ = socket.write_all(answer.as_bytes()).await;
        }
    });
    let (client, _watching) = show(json!({ "applications": [{ "name": "a", "addresses": [address] }] }));
    until(&client, "version 7.7.7").await;
    assert!(until(&client, "version unknown").await.contains("✓ Healthy"));
}

/// The program itself, in a place where all calls should go through a proxy.
#[tokio::test]
async fn no_proxy_gets_a_token() {
    let (proxy, asked) = stranger(ok(&json!({ "ok": true, "checks": [] }))).await;
    let (_shop, address) = shop(Health::new(), Some(TOKEN)).await;
    let list = json!({ "applications": [{ "name": "shop", "addresses": [address], "token_file": "token" }] });
    let folder = Folder::new(&[("list.json", &list.to_string()), ("token", TOKEN)]);
    let port = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
    let mut program = tokio::process::Command::new(env!("CARGO_BIN_EXE_ironwire-board"));
    for name in ["http_proxy", "HTTP_PROXY", "ALL_PROXY", "https_proxy"] {
        program.env(name, &proxy);
    }
    program.env_remove("NO_PROXY").env_remove("no_proxy").env("HOST", "127.0.0.1").env("PORT", port.to_string());
    let mut program = program.env("BOARD_LIST", folder.0.join("list.json")).kill_on_drop(true).spawn().unwrap();
    let get = async || {
        let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
        socket.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await?;
        let mut page = String::new();
        socket.read_to_string(&mut page).await?;
        std::io::Result::Ok(page)
    };
    let mut page = String::new();
    for _ in 0..200 {
        page = get().await.unwrap_or_default();
        if page.contains("version 1.2.3") {
            break;
        }
        tokio::time::sleep(SOON).await;
    }
    assert!(page.contains("version 1.2.3"), "{page}");
    assert_eq!(asked.lock().unwrap().len(), 0);
    program.kill().await.unwrap();
}

#[tokio::test]
async fn a_slow_one_does_not_hold_up_the_others() {
    // It takes the connection, and says nothing.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_at = format!("http://{}", silent.local_addr().unwrap());
    let (_shop, address) = shop(Health::new(), None).await;
    let (client, _watching) = show(json!({ "applications": [
        { "name": "silent", "addresses": [silent_at] },
        { "name": "shop", "addresses": [address] },
    ] }));
    let page = until(&client, "✓ Healthy").await;
    assert!(page.contains("… Not asked yet"), "{page}");
    until(&client, "It takes too long to answer.").await;
}

#[tokio::test]
async fn who_may_see_it() {
    let list = json!({ "applications": [{ "name": "shop", "addresses": ["http://127.0.0.1:1"] }] });
    let board = Board::new(read(&list).unwrap()).unwrap();
    assert!(board.app(Some("too short")).is_err());
    let open = TestClient::new(board.app(None).unwrap());
    for (host, status) in [("localhost:8095", 200), ("127.0.0.1", 200), ("evil.example", 421)] {
        assert_eq!(open.get("/").header("Host", host).send().await.status(), status, "{host}");
    }
    let closed = TestClient::new(board.app(Some("sixteen letters:")).unwrap());
    let get = async |path: &str, value: &str| {
        let request = closed.get(path).header("Host", "board.example");
        let request = if value.is_empty() { request } else { request.header("Authorization", value) };
        request.send().await
    };
    // `ada:sixteen letters:` and `:sixteen letters:`
    for right in ["Basic YWRhOnNpeHRlZW4gbGV0dGVyczo=", "basic OnNpeHRlZW4gbGV0dGVyczo="] {
        assert_eq!(get("/", right).await.status(), 200, "{right}");
    }
    // Nothing, another scheme, no `:`, without its last letter, and not Base64.
    let wrong = [
        "",
        "Other YWRhOnNpeHRlZW4gbGV0dGVyczo=",
        "Basic",
        "Basic c2l4dGVlbg==",
        "Basic YWRhOnNpeHRlZW4gbGV0dGVycw==",
        "Basic !",
    ];
    for wrong in wrong {
        for path in ["/", "/board.css", "/other"] {
            let answer = get(path, wrong).await;
            assert_eq!(answer.status(), 401, "{path} {wrong}");
            assert!(answer.header("www-authenticate").starts_with("Basic ") && !answer.text().contains("shop"));
        }
    }
    let style = get("/board.css", "Basic YWRhOnNpeHRlZW4gbGV0dGVyczo=").await;
    assert_eq!(style.header("content-type"), "text/css; charset=utf-8");
}

#[test]
fn a_list_that_is_wrong() {
    let one = |name: &str, address: &str| json!({ "name": name, "addresses": [address] });
    let list = |all: Value| json!({ "applications": all });
    let good = "http://127.0.0.1:8090";
    assert!(
        read(&list(json!([one("a", good), one("b", "https://B.example/"), one("c", "http://[::1]:8090")]))).is_ok()
    );
    for (wrong, why) in [
        (list(json!([])), "there is no application"),
        (list(json!([one("", good)])), "needs a name"),
        (list(json!([one("a", good), one("a", "http://b")])), "is there twice"),
        (list(json!([one("a", good), one("b", "http://127.0.0.1:8090/")])), "is there already"),
        (list(json!([{ "name": "a", "addresses": [] }])), "has no address"),
        (list(json!([one("a", "127.0.0.1:8090")])), "is no address"),
        (list(json!([one("a", "ftp://127.0.0.1")])), "is no address"),
        (list(json!([one("a", "http://user:pw@127.0.0.1")])), "is no address"),
        (list(json!([one("a", "http://127.0.0.1/health")])), "is no address"),
        (list(json!([one("a", "http://127.0.0.1?a")])), "is no address"),
        (list(json!([{ "name": "a", "addresses": [good], "token": TOKEN }])), "unknown field `token`"),
        (list(json!([{ "name": "a", "addresses": [good], "token_file": "none" }])), "No such file"),
        (list(json!([{ "name": "a", "addresses": [good], "token_file": "odd" }])), "has no token in it"),
        (list(json!([{ "name": "a", "addresses": [good], "token_file": "empty" }])), "has no token in it"),
        // The same place, written in another way.
        (list(json!([one("a", "http://a"), one("b", "http://A:80")])), "is there already"),
        (list(json!([one("a", "http://a."), one("b", "http://a")])), "leave out the dot"),
        (list(json!([{ "name": "a", "addresses": [good], "token_file": "word" }])), "has no token in it"),
        // Another place than it looks like.
        (list(json!([one("a", "http://010.0.0.7:8090")])), "which means http://8.0.0.7:8090"),
        (list(json!([one("a", "http://127.1:8090")])), "which means http://127.0.0.1:8090"),
        (list(json!([one("a", "http://0x7f000001")])), "which means http://127.0.0.1"),
        (list(json!([one("a", "http://10.0.0.7\t.example")])), "which means"),
        (list(json!([one("a", "http:/127.0.0.1")])), "is no address"),
        (list(json!([one("a", "http://[::1]:x")])), "is no address"),
        (json!({ "grafana": "javascript:alert(1)", "applications": [one("a", good)] }), "is no address"),
    ] {
        let error = read(&wrong).unwrap_err().to_string();
        assert!(error.contains(why) && error.contains("list.json"), "{wrong}: {error}");
    }
    let many: Vec<String> = (0..1001).map(|it| format!("http://a{it}")).collect();
    let error = read(&list(json!([{ "name": "a", "addresses": many }]))).unwrap_err().to_string();
    assert!(error.contains("more than 1000"), "{error}");
}
