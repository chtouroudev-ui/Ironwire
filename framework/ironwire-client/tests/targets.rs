//! Which path a request goes to, with text from outside in it.

mod common;

use common::Fake;
use ironwire_client::{Client, ClientConfig, Failure};
use ironwire_web::{Path, Router, Server, get};

fn client(fake: &Fake) -> Client {
    Client::new(ClientConfig::new(format!("{}/api", fake.url))).unwrap()
}

#[tokio::test]
async fn a_path_that_would_lead_elsewhere_is_refused() {
    let fake = Fake::start([]).await;
    let client = client(&fake);
    let bad = [
        "..\\internal",
        "\\..\\..\\internal",
        "..",
        "../internal",
        ".",
        "./x",
        "%2e%2e",
        "%2E.",
        "a\tb",
        "a\r\nb",
        "a\0",
        "a\u{85}b",
        "a b",
        "a ",
        "é",
        "a#b",
        "a?b#c",
        "a?b\nc",
    ];
    for id in bad {
        for target in [format!("/items/{id}"), format!("{}/items/{id}", fake.url)] {
            let error = client.get(&target).send().await.map(|it| it.status()).unwrap_err();
            assert!(matches!(error.failure(), Failure::Invalid(_)), "{target:?}: {error}");
        }
    }
    assert_eq!(fake.count(), 0);
}

#[tokio::test]
async fn a_path_goes_as_it_is_written() {
    let fake = Fake::start([]).await;
    let client = client(&fake);
    for path in
        ["/", "/items/7", "/items/", "/a//b", "/a%2Fb%5c", "/a;b=c,d:e@f", "/...", "/..a/b..", "/a?b=/../c&d=%20"]
    {
        client.get(path).send().await.unwrap();
        let start = format!("GET /api{path} HTTP/1.1\r\n");
        assert!(fake.requests().last().unwrap().starts_with(&start), "{path}");
    }
    for (end, target) in [("", "/"), ("/", "/"), ("?a=1", "/?a=1")] {
        client.get(&format!("{}{end}", fake.url)).send().await.unwrap();
        assert!(fake.requests().last().unwrap().starts_with(&format!("GET {target} HTTP/1.1\r\n")), "{end}");
    }
}

#[tokio::test]
async fn a_segment_stays_one_segment() {
    let fake = Fake::start([]).await;
    let client = client(&fake);
    for (value, encoded) in [
        ("7", "7"),
        ("a/b", "a%2Fb"),
        ("..\\internal", "..%5Cinternal"),
        ("../internal", "..%2Finternal"),
        ("%2e%2e", "%252e%252e"),
        ("7?all=true", "7%3Fall%3Dtrue"),
        ("a#b;c&d+e f", "a%23b%3Bc%26d%2Be%20f"),
        ("é\r\n\0", "%C3%A9%0D%0A%00"),
        ("...", "..."),
        ("a-b._~", "a-b._~"),
    ] {
        client.get("/items").segment(value).segment("parts").query("q", value).send().await.unwrap();
        let start = format!("GET /api/items/{encoded}/parts?q=");
        assert!(fake.requests().last().unwrap().starts_with(&start), "{value:?}");
        client.get("/items/?a=1").segment(value).send().await.unwrap();
        assert!(
            fake.requests().last().unwrap().starts_with(&format!("GET /api/items/{encoded}?a=1 HTTP")),
            "{value:?}"
        );
    }
    client.get("/").segment(7).send().await.unwrap();
    assert!(fake.requests().last().unwrap().starts_with("GET /api/7 HTTP"));
    let count = fake.count();
    for bad in ["", ".", ".."] {
        let error = client.get("/items").segment(bad).segment("x").send().await.map(|it| it.status()).unwrap_err();
        assert!(matches!(error.failure(), Failure::Invalid(_)), "{bad:?}: {error}");
    }
    assert_eq!(fake.count(), count);
}

/// A server of `ironwire-web` gets back what was put in.
#[tokio::test]
async fn a_segment_arrives_as_it_was() {
    let app = Router::new()
        .route("/items/:id", get(async |Path(id): Path<String>| format!("item {id}")))
        .route("/internal", get(async || "a secret"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = Server::new(app.with_state(()), Default::default());
    tokio::spawn(async move { server.serve(listener, std::future::pending()).await });
    let client = Client::new(ClientConfig::new(url)).unwrap();
    for id in ["..\\internal", "7?all=true", "a b&c=é", "%2e%2e", "...;x"] {
        let answer = client.get("/items").segment(id).send().await.unwrap();
        assert_eq!(answer.body(), format!("item {id}").as_str());
    }
}
