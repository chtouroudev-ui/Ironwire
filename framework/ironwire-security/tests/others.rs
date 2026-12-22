//! Client credentials and CORS.

mod common;

use common::{CLIENT, Provider, SECRET};
use ironwire_security::{Auth, ClientCredentials, Cors, CredentialsConfig};
use ironwire_test::TestClient;
use ironwire_web::{Request, Router, StatusCode, get, post};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn credentials(provider: &Provider) -> CredentialsConfig {
    CredentialsConfig {
        token_url: format!("{}/token", provider.url),
        client_id: CLIENT.to_string(),
        client_secret: SECRET.to_string(),
        scopes: vec!["read".to_string(), "write".to_string()],
        audience: Some("stock-api".to_string()),
    }
}

#[tokio::test]
async fn client_credentials() {
    let provider = Provider::start().await;
    let client = ClientCredentials::new(credentials(&provider)).unwrap();
    let count = || provider.behaviour.lock().unwrap().token_requests.len();
    // Many callers, one token.
    let all: Vec<_> = (0..20)
        .map(|_| {
            let client = client.clone();
            tokio::spawn(async move { client.token().await.unwrap().secret().to_string() })
        })
        .collect();
    let mut tokens = Vec::new();
    for token in all {
        tokens.push(token.await.unwrap());
    }
    tokens.dedup();
    assert_eq!((tokens.len(), count()), (1, 1));
    let request = provider.behaviour.lock().unwrap().token_requests[0].clone();
    assert_eq!(request["grant_type"], "client_credentials");
    assert_eq!(request["scope"], "read write");
    assert_eq!(request["audience"], "stock-api");
    assert!(!request.contains_key("client_secret"));

    client.forget().await;
    assert_ne!(client.token().await.unwrap().secret(), tokens[0]);
    assert_eq!(count(), 2);

    // One that is about to end is not kept, nor is one without an end.
    for lifetime in [Some(20), None] {
        provider.change(|it| it.token_lifetime = lifetime);
        client.forget().await;
        let before = count();
        client.token().await.unwrap();
        client.token().await.unwrap();
        assert_eq!(count(), before + 2, "{lifetime:?}");
    }

    // One request and one error for all who wait, and for a moment after.
    let away = (Some(StatusCode::BAD_GATEWAY), Duration::from_millis(300));
    provider.change(|it| (it.token_status, it.token_delay) = away);
    client.forget().await;
    let before = provider.token_calls();
    let all: Vec<_> = (0..20)
        .map(|_| {
            let client = client.clone();
            tokio::spawn(async move { client.token().await.unwrap_err() })
        })
        .collect();
    for error in all {
        let error = error.await.unwrap();
        assert_eq!((error.status().as_u16(), error.cause().is_some()), (503, true));
    }
    assert!(client.token().await.is_err());
    assert_eq!(provider.token_calls(), before + 1);
    // Then it is asked again.
    provider.change(|it| (it.token_status, it.token_delay) = (None, Duration::ZERO));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    client.token().await.unwrap();
    assert_eq!(provider.token_calls(), before + 2);

    let wrong = CredentialsConfig { client_secret: "wrong".to_string(), ..credentials(&provider) };
    let error = ClientCredentials::new(wrong).unwrap().token().await.unwrap_err();
    assert_eq!(error.status(), 503);
    let plain = CredentialsConfig { token_url: "http://id.example/token".to_string(), ..credentials(&provider) };
    assert!(ClientCredentials::new(plain).is_err());
}

#[tokio::test]
async fn nobody_makes_it_read_a_body() {
    let auth = Auth::new();
    let app = Router::new().route("/", post(async || "changed")).before_body(async |auth: Auth, request: Request<()>| {
        auth.authenticate(request.method(), request.headers(), request.extensions()).await.map(drop)
    });
    let mut connection = TestClient::new(app.with_state(auth)).connect();
    connection.write_all(b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 1000\r\n\r\n").await.unwrap();
    let mut answer = String::new();
    connection.read_to_string(&mut answer).await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 401 "), "{answer}");
}

fn site(cors: Option<Cors>) -> TestClient {
    let auth = Auth::new();
    let app = Router::new().route("/", get(async || "hello").post(async || "changed")).route_layer(auth.require_user());
    let app = app.route("/open", get(async || "open"));
    TestClient::new(match cors {
        Some(cors) => app.layer(cors.layer()).with_state(auth),
        None => app.with_state(auth),
    })
}

#[tokio::test]
async fn cors_is_closed_unless_it_is_opened() {
    let origin = "https://app.example.com";
    for client in [site(None), site(Some(Cors::default())), site(Some(Cors::from_env().unwrap()))] {
        for method in ["GET", "OPTIONS"] {
            let request = client.request(method, "/open").header("Origin", origin);
            let response = request.header("Access-Control-Request-Method", "GET").send().await;
            for name in response.headers().keys() {
                assert!(!name.as_str().starts_with("access-control-allow"), "{name}");
            }
        }
    }

    let client = site(Some(Cors::allow([origin, "http://localhost:3000"]).unwrap()));
    let ask = async |origin: &str| {
        let request = client.request("OPTIONS", "/").header("Origin", origin);
        let request = request.header("Access-Control-Request-Method", "POST");
        request.header("Access-Control-Request-Headers", "authorization").send().await
    };
    // The question before a request has no token, and gets an answer.
    let response = ask(origin).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.header("access-control-allow-origin"), origin);
    assert!(response.header("access-control-allow-methods").contains("POST"));
    assert!(response.header("access-control-allow-headers").contains("authorization"));
    assert_eq!(response.header("access-control-allow-credentials"), "");
    assert_eq!(ask("http://localhost:3000").await.header("access-control-allow-origin"), "http://localhost:3000");
    for other in ["https://evil.example", "https://app.example.com.evil.example", "http://app.example.com", "null"] {
        assert_eq!(ask(other).await.header("access-control-allow-origin"), "", "{other}");
    }
    // The page can read why it was refused, and the request itself needs a user.
    let response = client.get("/").header("Origin", origin).send().await;
    assert_eq!(response.status(), 401);
    assert_eq!(response.header("access-control-allow-origin"), origin);

    let no_origins = ["app.example.com", "https://app.example.com/", "https://a.example/x", "ftp://a.example"];
    for bad in no_origins.into_iter().chain(["*", "null", ""]) {
        assert!(Cors::allow([bad]).is_err(), "{bad}");
    }
}
