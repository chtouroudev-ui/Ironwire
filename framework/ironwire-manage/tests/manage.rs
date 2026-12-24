use ironwire_manage::{Health, Manage, ManageConfig};
use ironwire_test::{TestClient, TestResponse};
use ironwire_web::BoxError;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn client(manage: Manage) -> TestClient {
    let config = ManageConfig { token: Some(TOKEN.to_string()), ..ManageConfig::default() };
    TestClient::new(manage.app(&config).unwrap())
}

async fn ask(client: &TestClient, path: &str) -> TestResponse {
    client.get(path).header("authorization", &format!("Bearer {TOKEN}")).send().await
}

async fn fine() -> Result<(), BoxError> {
    Ok(())
}

#[tokio::test]
async fn it_shows_what_it_was_told() {
    let bare = client(Manage::new("shop", "1.2.3"));
    let info = ask(&bare, "/info").await;
    assert_eq!(info.json::<Value>(), json!({"name": "shop", "version": "1.2.3", "uptime_seconds": "0"}));
    assert_eq!(info.header("cache-control"), "no-store");
    assert_eq!(ask(&bare, "/health").await.json::<Value>(), json!({"ok": true, "checks": []}));
    for path in ["/settings", "/metrics", "/", "/env"] {
        assert_eq!(ask(&bare, path).await.status(), 404, "{path}");
    }

    let manage = Manage::new("shop", "1.2.3").info("commit", "abc").setting("PAGE_SIZE", 50);
    let full = client(manage.metrics(|| Ok("orders_total 7\n".to_string())));
    assert_eq!(ask(&full, "/info").await.json::<Value>()["commit"], "abc");
    assert_eq!(ask(&full, "/settings").await.json::<Value>(), json!({"PAGE_SIZE": "50"}));
    let metrics = ask(&full, "/metrics").await;
    assert_eq!(metrics.text(), "orders_total 7\n");
    assert_eq!(metrics.header("content-type"), "text/plain; version=0.0.4; charset=utf-8");

    let broken = client(Manage::new("shop", "1").metrics(|| Err("the cause".into())));
    let answer = ask(&broken, "/metrics").await;
    assert!(answer.status() == 500 && !answer.text().contains("the cause"), "{}", answer.text());
}

#[tokio::test]
async fn health() {
    let up = Arc::new(AtomicBool::new(false));
    let database = {
        let up = up.clone();
        move || {
            let up = up.load(Ordering::SeqCst);
            async move { if up { Ok(()) } else { Err("postgres://shop:hunter2@db refused".into()) as Result<(), BoxError> } }
        }
    };
    let hangs = || std::future::pending::<Result<(), BoxError>>();
    let panics = || async {
        assert!(TOKEN.is_empty(), "on purpose");
        Ok::<_, BoxError>(())
    };
    let health = Health::new()
        .check("database", database)
        .optional("mail", hangs)
        .optional("queue", hangs)
        .optional("search", panics);
    let client = client(Manage::new("shop", "1").health(health.clone()));

    let begin = Instant::now();
    let answer = ask(&client, "/health").await;
    assert!(begin.elapsed() < Duration::from_secs(4), "{:?}", begin.elapsed());
    assert_eq!(answer.status(), 503);
    assert!(!answer.text().contains("hunter2") && !answer.text().contains("refused"), "{}", answer.text());
    let seen: Value = answer.json();
    let checks = seen["checks"].as_array().unwrap();
    let short: Vec<_> =
        checks.iter().map(|it| (it["name"].as_str().unwrap(), it["ok"] == true, it["needed"] == true)).collect();
    assert_eq!(
        (&seen["ok"], short),
        (
            &json!(false),
            vec![("database", false, true), ("mail", false, false), ("queue", false, false), ("search", false, false)]
        )
    );
    let error = health.clone().ready().await.unwrap_err().to_string();
    assert_eq!(error, "there is no database");

    // It comes back; what is optional does not matter.
    up.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let answer = ask(&client, "/health").await;
    assert_eq!((answer.status().as_u16(), &answer.json::<Value>()["ok"]), (200, &json!(true)));
    health.ready().await.unwrap();
}

/// However many ask, the services are asked once a second.
#[tokio::test]
async fn many_ask_for_the_health() {
    let count = Arc::new(AtomicU32::new(0));
    let own = count.clone();
    let slow = move || {
        own.fetch_add(1, Ordering::SeqCst);
        async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Ok::<_, BoxError>(())
        }
    };
    let health = Health::new().check("database", slow);
    let asked: Vec<_> = (0..100)
        .map(|_| {
            let health = health.clone();
            tokio::spawn(async move { health.report().await.ok })
        })
        .collect();
    for it in asked {
        assert!(it.await.unwrap());
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    // Also when those who ask do not wait.
    for _ in 0..5 {
        assert!(tokio::time::timeout(Duration::from_millis(5), health.report()).await.is_err());
    }
    health.report().await;
    assert_eq!(count.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn who_may_ask() {
    // A web page whose name was given the address of this machine.
    let open = TestClient::new(Manage::new("shop", "1").app(&ManageConfig::default()).unwrap());
    for path in ["/info", "/health", "/ready", "/nothing"] {
        let request = format!("GET {path} HTTP/1.1\r\nHost: evil.example:8090\r\nConnection: close\r\n\r\n");
        let answer = String::from_utf8(open.raw(request.as_bytes()).await).unwrap();
        assert!(answer.starts_with("HTTP/1.1 421 "), "{path}: {answer}");
    }

    let config = ManageConfig { token: Some(TOKEN.to_string()), ..ManageConfig::default() };
    let closed = TestClient::new(Manage::new("shop", "1").app(&config).unwrap());
    let with = async |value: &str| closed.get("/info").header("authorization", value).send().await;
    assert_eq!(with(&format!("Bearer {TOKEN}")).await.status(), 200);
    assert_eq!(with(&format!("bearer {TOKEN}")).await.status(), 200);
    let (nearly, begin) = (&TOKEN[1..], &TOKEN[..31]);
    for wrong in [
        "",
        "Bearer",
        "Bearer ",
        TOKEN,
        &format!("Bearer {nearly}"),
        &format!("Bearer {begin}"),
        &format!("Bearer {TOKEN}0"),
        &format!("Basic  {TOKEN}"),
    ] {
        assert_eq!(with(wrong).await.status(), 401, "{wrong}");
    }
    let right = format!("Bearer {TOKEN}");
    let twice = closed.get("/info").header("authorization", "Bearer 1").header("authorization", &right).send().await;
    assert_eq!(twice.status(), 401);
    for path in ["/info", "/health", "/ready", "/nothing"] {
        let answer = closed.get(path).send().await;
        assert_eq!((answer.status().as_u16(), answer.header("www-authenticate")), (401, "Bearer"), "{path}");
    }
}

#[test]
fn settings() {
    let read = |address: &str, token: &str| {
        let (address, token) = (address.to_string(), token.to_string());
        ManageConfig::from_variables(move |name| match name {
            "MANAGEMENT_ADDRESS" => Some(address.clone()),
            "MANAGEMENT_TOKEN" => Some(token.clone()),
            _ => None,
        })
    };
    let default = read("", "").unwrap();
    assert_eq!((default.address.to_string().as_str(), default.token), ("127.0.0.1:8090", None));
    for address in ["127.0.0.1:1", "[::1]:1", "[::ffff:127.0.0.1]:1"] {
        assert!(read(address, "").is_ok(), "{address}");
    }
    for address in ["0.0.0.0:8090", "[::]:8090", "10.0.0.7:8090"] {
        let error = read(address, "").unwrap_err().to_string();
        assert!(error.contains("MANAGEMENT_TOKEN has to be set"), "{error}");
        assert!(read(address, TOKEN).is_ok());
    }
    let short = read("", &TOKEN[1..]).unwrap_err().to_string();
    assert!(short.contains("at least 32") && !short.contains(&TOKEN[1..]), "{short}");
    assert!(read("", &format!("{TOKEN} {TOKEN}")).unwrap_err().to_string().contains("can only have"));
    let config = read("0.0.0.0:8090", TOKEN).unwrap();
    assert!(!format!("{config:?}").contains(TOKEN));
    // Also if it was not read from variables.
    let open = ManageConfig { address: "0.0.0.0:0".parse().unwrap(), token: None };
    assert!(Manage::new("shop", "1").app(&open).is_err());
}

async fn get(address: std::net::SocketAddr) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(address).await?;
    stream.write_all(b"GET /info HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await?;
    let mut text = String::new();
    stream.read_to_string(&mut text).await?;
    Ok(text)
}

#[tokio::test]
async fn it_listens_and_stops() {
    let any = || ManageConfig { address: "127.0.0.1:0".parse().unwrap(), token: None };
    let manage = Manage::new("shop", "1").health(Health::new().check("database", fine));
    let running = manage.clone().start(any()).await.unwrap();
    let address = running.address();
    assert!(get(address).await.unwrap().starts_with("HTTP/1.1 200"));
    let taken = manage.clone().start(ManageConfig { address, token: None }).await;
    assert!(taken.is_err(), "the address is taken");
    running.stop().await;
    assert!(get(address).await.is_err());

    // Or if it is forgotten.
    let running = manage.start(any()).await.unwrap();
    let address = running.address();
    drop(running);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(get(address).await.is_err());
}

#[test]
#[should_panic(expected = "a check with the name database")]
fn one_name_twice() {
    let _ = Health::new().check("database", fine).optional("database", fine);
}

/// Somebody who opens connections without a pause and says nothing, says half of something,
/// or asks without the token and stays. All come from the address of the probe.
#[tokio::test]
async fn a_probe_always_gets_through() {
    let token = "0123456789abcdef0123456789abcdef";
    let config = ManageConfig { address: "127.0.0.1:0".parse().unwrap(), token: Some(token.to_string()) };
    let running = Manage::new("shop", "1").start(config).await.unwrap();
    let address = running.address();
    for sent in ["", "GET /health HT", "GET /health HTTP/1.1\r\nHost: a\r\n\r\n"] {
        let mut open = Vec::new();
        for _ in 0..300 {
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            let _ = stream.write_all(sent.as_bytes()).await;
            open.push(stream);
        }
        let begin = std::time::Instant::now();
        for _ in 0..20 {
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            let request = format!(
                "GET /health HTTP/1.1\r\nHost: a\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut answer = String::new();
            let read = tokio::time::timeout(Duration::from_secs(4), stream.read_to_string(&mut answer)).await;
            read.expect("an answer in time").unwrap();
            assert!(answer.starts_with("HTTP/1.1 200"), "{sent:?}: {answer}");
        }
        assert!(begin.elapsed() < Duration::from_secs(1), "{sent:?}: {:?}", begin.elapsed());
    }
    running.stop().await;
}
