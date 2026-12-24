//! Access tokens that the authorization server is asked about, and scopes.

mod common;

use common::{AUDIENCE, CLIENT, Provider, SECRET, now};
use ironwire_security::{Auth, AuthUser, IntrospectionConfig, Introspector, JwtConfig, JwtVerifier};
use ironwire_test::{TestClient, TestResponse};
use ironwire_web::{App, Router, StatusCode, get};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

fn config(provider: &Provider) -> IntrospectionConfig {
    let url = format!("{}/introspect", provider.url);
    IntrospectionConfig::new(url, CLIENT, SECRET, provider.url.clone(), AUDIENCE)
}

fn app(auth: Auth) -> App {
    let scoped = Router::new().route("/write", get(async || "written")).route_layer(auth.require_scope("items:write"));
    let admin = Router::new().route("/admin", get(async || "in")).route_layer(auth.require_role("ADMIN"));
    let router = Router::new().route("/me", get(async |user: AuthUser| format!("{} {:?}", user.subject(), user.scopes())));
    let router = router.route("/inside", get(async |user: AuthUser| user.require_scope("a b").map(|()| "in")));
    router.nest("", scoped).nest("", admin).with_state(auth)
}

fn client(config: IntrospectionConfig) -> TestClient {
    TestClient::new(app(Auth::new().with_introspection(Introspector::new(config).unwrap())))
}

fn good(provider: &Provider) -> Value {
    json!({
        "active": true, "iss": provider.url, "aud": [AUDIENCE, "other"], "sub": "user-1", "exp": now() + 300,
        "scope": "items:read items:write", "roles": ["USER"], "token_type": "Bearer",
    })
}

fn know(provider: &Provider, token: &str, answer: Value) {
    provider.change(|it| drop(it.known_tokens.insert(token.to_string(), answer)));
}

fn asked(provider: &Provider) -> usize {
    provider.introspections.load(Ordering::SeqCst)
}

async fn send(client: &TestClient, path: &str, token: &str) -> TestResponse {
    client.get(path).header("authorization", &format!("Bearer {token}")).send().await
}

#[tokio::test]
async fn the_server_says_who_it_is() {
    let provider = Provider::start().await;
    know(&provider, "good", good(&provider));
    let client = client(config(&provider));
    assert_eq!(client.get("/me").send().await.status(), 401);
    assert_eq!(asked(&provider), 0);
    assert_eq!(send(&client, "/me", "good").await.text(), "user-1 [\"items:read\", \"items:write\"]");
    assert_eq!(send(&client, "/write", "good").await.status(), 200);
    assert_eq!(send(&client, "/admin", "good").await.status(), 403);
    // All of them with one question.
    assert_eq!(asked(&provider), 1);
}

#[tokio::test]
async fn scopes_are_checked_for_jwts_too() {
    let provider = Provider::start().await;
    let config = JwtConfig::new(provider.url.clone(), AUDIENCE, provider.jwks_url());
    let client = TestClient::new(app(Auth::new().with_jwt(JwtVerifier::new(config).unwrap())));
    let token = |name: &str, value: Value| {
        let mut claims = provider.claims();
        claims[name] = value;
        provider.key().token("RS256", &claims)
    };
    for (name, value, status) in [
        ("scope", json!("items:read items:write"), 200),
        ("scp", json!(["items:write"]), 200),
        ("scp", json!("items:write"), 200),
        ("scope", json!("items:read"), 403),
        ("scope", json!("items:write:all items ITEMS:WRITE"), 403),
        ("roles", json!(["items:write"]), 403),
        ("scope", json!({"items:write": true}), 403),
        ("cnf", json!({"jkt": "a"}), 401),
    ] {
        let response = send(&client, "/write", &token(name, value.clone())).await;
        assert_eq!(response.status().as_u16(), status, "{name} {value}");
        if status == 403 {
            let challenge = "Bearer error=\"insufficient_scope\", scope=\"items:write\"";
            assert_eq!(response.header("www-authenticate"), challenge);
        }
    }
    assert_eq!(client.get("/write").send().await.status(), 401);
    // What cannot be a scope is never in the header.
    let response = send(&client, "/inside", &token("scope", json!("a b"))).await;
    assert_eq!(response.status(), 403);
    assert_eq!(response.header("www-authenticate"), "Bearer error=\"insufficient_scope\"");
}

#[test]
#[should_panic(expected = "is not one scope")]
fn two_scopes_are_not_one() {
    Auth::new().require_scope("items:read items:write");
}

#[tokio::test]
async fn other_answers_are_refused() {
    let provider = Provider::start().await;
    let client = client(config(&provider));
    let changes = [
        ("active", json!(false)),
        ("iss", json!("https://other.example")),
        ("aud", json!("other")),
        ("aud", json!([])),
        ("aud", Value::Null),
        ("sub", json!("")),
        ("sub", Value::Null),
        ("exp", json!(now() - 1)),
        ("nbf", json!(now() + 120)),
        ("token_type", json!("DPoP")),
        ("cnf", json!({"x5t#S256": "a"})),
    ];
    for (number, (name, value)) in changes.into_iter().enumerate() {
        let mut answer = good(&provider);
        answer[name] = value.clone();
        if value.is_null() {
            answer.as_object_mut().unwrap().remove(name);
        }
        know(&provider, &format!("token-{number}"), answer);
        let response = send(&client, "/me", &format!("token-{number}")).await;
        assert_eq!(response.status(), 401, "{name} {value}");
        assert_eq!(response.header("www-authenticate"), "Bearer error=\"invalid_token\"");
    }
    // Servers may leave these out.
    let mut answer = good(&provider);
    for name in ["iss", "exp", "token_type"] {
        answer.as_object_mut().unwrap().remove(name);
    }
    know(&provider, "short", answer);
    assert_eq!(send(&client, "/me", "short").await.status(), 200);
}

#[tokio::test]
async fn an_answer_is_not_kept_for_long() {
    let provider = Provider::start().await;
    let [mut ends, stays] = [good(&provider), good(&provider)];
    ends["exp"] = json!(now() + 2);
    know(&provider, "ends", ends);
    know(&provider, "stays", stays);
    let client = client(IntrospectionConfig { keep_for: Duration::from_secs(4), ..config(&provider) });
    for token in ["ends", "stays"] {
        assert_eq!(send(&client, "/me", token).await.status(), 200);
    }
    provider.change(|it| it.known_tokens.clear());
    // One that was taken back is good for a moment, but not after its end.
    assert_eq!(send(&client, "/me", "stays").await.status(), 200);
    tokio::time::sleep(Duration::from_millis(2100)).await;
    assert_eq!(send(&client, "/me", "ends").await.status(), 401);
    assert_eq!(send(&client, "/me", "stays").await.status(), 200);
    tokio::time::sleep(Duration::from_millis(2100)).await;
    assert_eq!(send(&client, "/me", "stays").await.status(), 401);

    // Without a cache, each request asks.
    know(&provider, "now", good(&provider));
    let client = self::client(IntrospectionConfig { keep_for: Duration::ZERO, ..config(&provider) });
    let before = asked(&provider);
    assert_eq!(send(&client, "/me", "now").await.status(), 200);
    provider.change(|it| it.known_tokens.clear());
    assert_eq!(send(&client, "/me", "now").await.status(), 401);
    assert_eq!(asked(&provider), before + 2);
}

#[tokio::test]
async fn one_question_for_many_requests() {
    let provider = Provider::start().await;
    know(&provider, "good", good(&provider));
    provider.change(|it| it.token_delay = Duration::from_millis(100));
    let client = Arc::new(client(config(&provider)));
    for token in ["good", "made-up"] {
        let before = asked(&provider);
        let all: Vec<_> = (0..50)
            .map(|_| {
                let client = client.clone();
                tokio::spawn(async move { send(&client, "/me", token).await.status() })
            })
            .collect();
        for one in all {
            assert_eq!(one.await.unwrap(), if token == "good" { 200 } else { 401 });
        }
        assert_eq!(asked(&provider), before + 1, "{token}");
    }
}

#[tokio::test]
async fn made_up_tokens_leave_places_for_others() {
    let provider = Provider::start().await;
    know(&provider, "good", good(&provider));
    let server = config(&provider);
    let one = TestClient::new(app(Auth::new().with_introspection(Introspector::new(server).unwrap())));
    let [one, other] = ["192.0.2.1:1000", "192.0.2.2:1000"].map(|it| Arc::new(one.from_address(it.parse().unwrap())));
    provider.change(|it| it.token_delay = Duration::from_millis(700));
    let flood: Vec<_> = (0..200)
        .map(|number| {
            let one = one.clone();
            tokio::spawn(async move { send(&one, "/me", &format!("made-up-{number}")).await.status() })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(asked(&provider), 16);
    let start = std::time::Instant::now();
    assert_eq!(send(&other, "/me", "good").await.status(), 200);
    assert!(start.elapsed() < Duration::from_millis(1300), "{:?}", start.elapsed());
    flood.iter().for_each(|it| it.abort());
}

/// Behind a proxy nobody has an address, and those who wait for the same answer wait
/// no longer than anybody else.
#[tokio::test]
async fn nobody_waits_for_long() {
    let provider = Provider::start().await;
    know(&provider, "good", good(&provider));
    let client = Arc::new(client(IntrospectionConfig { per_address: 0, ..config(&provider) }));
    provider.change(|it| it.token_delay = Duration::from_secs(8));
    let flood: Vec<_> = (0..64)
        .map(|number| {
            let client = client.clone();
            tokio::spawn(async move { send(&client, "/me", &format!("made-up-{number}")).await.status() })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let start = std::time::Instant::now();
    let good = [(); 4].map(|_| {
        let client = client.clone();
        tokio::spawn(async move { send(&client, "/me", "good").await.status() })
    });
    for one in good {
        assert_eq!(one.await.unwrap(), 503);
    }
    assert!((4900..6000).contains(&start.elapsed().as_millis()), "{:?}", start.elapsed());
    flood.iter().for_each(|it| it.abort());
}

#[tokio::test]
async fn no_answer_is_no_verdict() {
    let provider = Provider::start().await;
    know(&provider, "good", good(&provider));
    let client = client(config(&provider));
    let answers = [
        (StatusCode::BAD_GATEWAY, "<h1>Sorry</h1>"),
        (StatusCode::OK, "<h1>Sign in</h1>"),
        (StatusCode::OK, "{}"),
        (StatusCode::OK, "{\"active\": \"true\"}"),
        (StatusCode::FORBIDDEN, "{\"error\": \"access_denied\"}"),
    ];
    for (number, answer) in answers.into_iter().enumerate() {
        provider.change(|it| it.introspection = Some(answer));
        let response = send(&client, "/me", &format!("token-{number}")).await;
        assert_eq!(response.status(), 503, "{answer:?}");
        assert_eq!(response.header("retry-after"), "1");
    }
    // The next request in the same second does not ask again, later ones do.
    let before = asked(&provider);
    assert_eq!(send(&client, "/me", "good").await.status(), 503);
    assert_eq!(send(&client, "/me", "good").await.status(), 503);
    assert_eq!(asked(&provider), before + 1);
    provider.change(|it| it.introspection = None);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(send(&client, "/me", "good").await.status(), 200);
    // A wrong secret of the application is not the fault of the token.
    let wrong = IntrospectionConfig { client_secret: "wrong".to_string(), ..config(&provider) };
    assert_eq!(send(&self::client(wrong), "/me", "good").await.status(), 503);
    let away = IntrospectionConfig { url: "http://127.0.0.1:1/introspect".to_string(), ..config(&provider) };
    assert_eq!(send(&self::client(away), "/me", "good").await.status(), 503);
}

#[test]
fn settings() {
    let given = |changes: &'static [(&str, &str)]| {
        IntrospectionConfig::from_variables(move |name| {
            let changed = changes.iter().find(|it| it.0 == name).map(|it| it.1);
            let value = changed.or(match name {
                "INTROSPECTION_URL" => Some("https://id.example/introspect"),
                "INTROSPECTION_CLIENT_ID" => Some("api"),
                "INTROSPECTION_CLIENT_SECRET" => Some("the-secret"),
                "INTROSPECTION_ISSUER" => Some("https://id.example"),
                "INTROSPECTION_AUDIENCE" => Some("a,b"),
                _ => None,
            });
            value.filter(|it| !it.is_empty()).map(str::to_string)
        })
    };
    let config = given(&[]).unwrap();
    assert_eq!((config.audiences.len(), config.keep_for, config.per_address), (2, Duration::from_secs(10), 16));
    assert!(!format!("{config:?}").contains("the-secret"));
    assert_eq!(given(&[("MAX_CONNECTIONS_PER_ADDRESS", "0")]).unwrap().per_address, 0);
    assert_eq!(given(&[("INTROSPECTION_CACHE_SECONDS", "0")]).unwrap().keep_for, Duration::ZERO);
    for name in ["URL", "CLIENT_ID", "CLIENT_SECRET", "ISSUER", "AUDIENCE"] {
        let name = format!("INTROSPECTION_{name}");
        let lacks = IntrospectionConfig::from_variables(|it| (it != name).then(|| "https://a.example".to_string()));
        assert!(lacks.is_err(), "{name}");
    }
    let plain = IntrospectionConfig { url: "http://id.example/introspect".to_string(), ..given(&[]).unwrap() };
    assert!(Introspector::new(plain).is_err());
    assert!(Introspector::new(IntrospectionConfig { audiences: vec![], ..given(&[]).unwrap() }).is_err());
}

#[tokio::test]
async fn a_user_knows_the_end() {
    let provider = Provider::start().await;
    let end = now() + 300;
    let mut ends = good(&provider);
    ends["exp"] = json!(end);
    know(&provider, "ends", ends.clone());
    ends.as_object_mut().unwrap().remove("exp");
    know(&provider, "stays", ends);
    let auth = Auth::new().with_introspection(Introspector::new(config(&provider)).unwrap());
    let of = async |token: &str| {
        let headers = [(http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())];
        let headers = http::HeaderMap::from_iter(headers);
        let user = auth.authenticate(&http::Method::GET, &headers, &http::Extensions::new()).await.unwrap();
        user.expires().map(|it| it.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs())
    };
    assert_eq!((of("ends").await, of("stays").await), (Some(u64::try_from(end).unwrap()), None));
}
