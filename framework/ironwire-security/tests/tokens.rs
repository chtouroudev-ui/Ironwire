//! Access tokens: which ones are refused, the keys, the roles.

mod common;

use common::{AUDIENCE, Key, Provider, b64, hmac_token, now};
use ironwire_security::{Algorithm, Auth, AuthUser, JwtConfig, JwtVerifier, KeyCache};
use ironwire_test::{TestClient, TestResponse};
use ironwire_web::{AppError, FromRef, Router, get};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// A state that has more than an `Auth`.
#[derive(Clone)]
struct App {
    auth: Auth,
}

impl FromRef<App> for Auth {
    fn from_ref(app: &App) -> Auth {
        app.auth.clone()
    }
}

fn config(provider: &Provider) -> JwtConfig {
    JwtConfig::new(&provider.url, AUDIENCE, provider.jwks_url())
}

fn client(config: JwtConfig) -> TestClient {
    let auth = Auth::new().with_jwt(JwtVerifier::new(config).unwrap());
    let admin = Router::new()
        .route("/", get(async |user: AuthUser| user.subject().to_string()))
        .route_layer(auth.require_role("ADMIN"));
    let app = Router::new()
        .route("/me", get(async |user: AuthUser| format!("{} {}", user.subject(), user.roles().join(","))))
        .route("/members", get(async || "in"))
        // Around the two routes above, not those below.
        .route_layer(auth.require_user())
        .route("/open", get(async || "open"))
        .route("/maybe", get(async |user: Result<AuthUser, AppError>| user.is_ok().to_string()))
        .route("/handler", get(async |user: AuthUser| user.subject().to_string()))
        .nest("/admin", admin)
        .with_state(App { auth });
    TestClient::new(app)
}

async fn send(client: &TestClient, path: &str, token: &str) -> TestResponse {
    client.get(path).header("Authorization", &format!("Bearer {token}")).send().await
}

/// The claims with another value for one, or without it.
fn with(mut claims: Value, name: &str, value: Value) -> Value {
    if value.is_null() {
        claims.as_object_mut().unwrap().remove(name);
    } else {
        claims[name] = value;
    }
    claims
}

#[tokio::test]
async fn a_good_token() {
    let provider = Provider::start().await;
    let client = client(config(&provider));
    let token = provider.key().token("RS256", &provider.claims());
    let response = send(&client, "/me", &token).await;
    assert_eq!((response.status().as_u16(), response.text()), (200, "user-1 USER"));
    assert_eq!(send(&client, "/members", &token).await.text(), "in");
    assert_eq!(send(&client, "/handler", &token).await.text(), "user-1");
    assert_eq!(send(&client, "/maybe", &token).await.text(), "true");
    // The scheme has no case, and there can be a list of audiences.
    let several = with(provider.claims(), "aud", json!(["other", AUDIENCE]));
    let token = provider.key().token("RS256", &several);
    let response = client.get("/me").header("authorization", &format!("bEARER {token}")).send().await;
    assert_eq!(response.status(), 200);
    assert_eq!(provider.key_requests(), 1);
}

/// Who is let in by one `Auth` is still nobody to another, on the same request.
#[tokio::test]
async fn two_kinds_of_users() {
    let provider = Provider::start().await;
    let auth = |audience: &str| {
        let config = JwtConfig { audiences: vec![audience.to_string()], ..config(&provider) };
        Auth::new().with_jwt(JwtVerifier::new(config).unwrap())
    };
    let (public, staff) = (auth(AUDIENCE), auth("staff"));
    let app = Router::new()
        .route("/", get(async || "in"))
        .route_layer(staff.require_role("USER"))
        .route_layer(public.require_role("USER"))
        .with_state(public);
    let client = TestClient::new(app);
    let token = provider.key().token("RS256", &provider.claims());
    assert_eq!(send(&client, "/", &token).await.status(), 401);
    let both = with(provider.claims(), "aud", json!([AUDIENCE, "staff"]));
    assert_eq!(send(&client, "/", &provider.key().token("RS256", &both)).await.status(), 200);
}

#[tokio::test]
async fn nobody_is_signed_in() {
    let provider = Provider::start().await;
    let client = client(config(&provider));
    for path in ["/me", "/members", "/handler", "/admin"] {
        let response = client.get(path).send().await;
        assert_eq!(response.status(), 401, "{path}");
        assert_eq!(response.header("www-authenticate"), "Bearer");
        assert_eq!(response.header("content-type"), "application/problem+json");
    }
    assert_eq!(client.get("/open").send().await.text(), "open");
    assert_eq!(client.get("/maybe").send().await.text(), "false");
    // Nothing was worth a question to the issuer.
    assert_eq!(provider.key_requests(), 0);
    // An application that does not say how it knows its users has none.
    let bare = Router::new().route("/", get(async |_: AuthUser| "in")).with_state(Auth::new());
    let token = provider.key().token("RS256", &provider.claims());
    assert_eq!(send(&TestClient::new(bare), "/", &token).await.status(), 401);
}

#[tokio::test]
async fn refusals_look_like_other_errors() {
    let auth = Auth::new();
    let router = Router::new().route("/layer", get(async || "in")).route_layer(auth.require_user());
    let router = router.route("/argument", get(async |_: AuthUser| "in"));
    let app = router.on_error(|error| (error.status(), "mine")).with_state(auth);
    for path in ["/layer", "/argument"] {
        let response = TestClient::new(app.clone()).get(path).send().await;
        assert_eq!((response.status().as_u16(), response.text()), (401, "mine"), "{path}");
        assert_eq!(response.header("www-authenticate"), "Bearer", "{path}");
    }
}

#[tokio::test]
async fn bad_tokens_are_refused() {
    let provider = Provider::start().await;
    let client = client(config(&provider));
    let key = provider.key();
    let claims = provider.claims();
    let good = key.token("RS256", &claims);
    assert_eq!(send(&client, "/me", &good).await.status(), 200);

    let mut bad: Vec<(String, String)> = Vec::new();
    let url = &provider.url;
    for (what, name, value) in [
        ("expired", "exp", json!(now() - 31)),
        ("expired long ago", "exp", json!(1)),
        ("no end", "exp", Value::Null),
        ("an end that is text", "exp", json!((now() + 300).to_string())),
        ("an end below zero", "exp", json!(-1)),
        ("not yet valid", "nbf", json!(now() + 60)),
        ("a start that is text", "nbf", json!("soon")),
        ("another issuer", "iss", json!("https://evil.example")),
        ("an issuer with a slash", "iss", json!(format!("{url}/"))),
        ("a list of issuers", "iss", json!([url, "https://evil.example"])),
        ("no issuer", "iss", Value::Null),
        ("another audience", "aud", json!("other-api")),
        ("a longer audience", "aud", json!("items-api-2")),
        ("other audiences", "aud", json!(["a", "b"])),
        ("an empty list of audiences", "aud", json!([])),
        ("no audience", "aud", Value::Null),
        ("no subject", "sub", Value::Null),
        ("an empty subject", "sub", json!("")),
        ("a subject that is a number", "sub", json!(1)),
    ] {
        bad.push((what.to_string(), key.token("RS256", &with(claims.clone(), name, value))));
    }

    let head = |algorithm: &str| json!({"typ": "JWT", "alg": algorithm, "kid": "first"});
    let own = Key::rsa("first");
    let own_head = json!({"alg": "RS256", "kid": "first", "jwk": own.jwk()});
    let needs = json!({"alg": "RS256", "kid": "first", "crit": ["b64"], "b64": true});
    let parts: Vec<&str> = good.split('.').collect();
    let forged = with(claims.clone(), "roles", json!(["ADMIN"]));
    for (what, token) in [
        ("an algorithm that is not allowed", key.token("RS512", &claims)),
        ("another one that is not", key.token("PS256", &claims)),
        ("a head that lies about the algorithm", key.token_with(&head("RS256"), "PS256", &claims)),
        ("another key under the right ID", own.token("RS256", &claims)),
        ("an EC key under the right ID", Key::ec("first").token("ES256", &claims)),
        ("its own key in the head", own.token_with(&own_head, "RS256", &claims)),
        ("an extension that has to be understood", key.token_with(&needs, "RS256", &claims)),
        ("no signature", format!("{}.{}.", parts[0], parts[1])),
        ("two parts", format!("{}.{}", parts[0], parts[1])),
        ("four parts", format!("{good}.{}", parts[2])),
        ("other claims", format!("{}.{}.{}", parts[0], b64(forged.to_string()), parts[2])),
        ("not a token", "abc".to_string()),
        ("nothing", String::new()),
    ] {
        bad.push((what.to_string(), token));
    }
    for name in ["none", "None", "NONE", "nOnE", ""] {
        let message = format!("{}.{}", b64(head(name).to_string()), b64(claims.to_string()));
        bad.push((format!("algorithm {name:?} without a signature"), format!("{message}.")));
        bad.push((format!("algorithm {name:?} with one"), format!("{message}.{}", parts[2])));
    }
    // The public key as an HMAC secret, in every form that it has.
    for (form, secret) in key.public_forms().iter().enumerate() {
        for name in ["HS256", "RS256"] {
            let token = hmac_token(&head(name), secret, &claims);
            bad.push((format!("{name}, HMAC with form {form} of the public key"), token));
        }
    }
    // A changed letter in the signature. The last letter has bits that mean
    // nothing, and that have to be right all the same.
    for at in (0..parts[2].len()).step_by(40).chain([parts[2].len() - 1]) {
        let mut signature = parts[2].as_bytes().to_vec();
        signature[at] = if signature[at] == b'A' { b'B' } else { b'A' };
        let signature = String::from_utf8(signature).unwrap();
        bad.push((format!("letter {at} of the signature"), format!("{}.{}.{signature}", parts[0], parts[1])));
    }

    for (what, token) in &bad {
        let response = send(&client, "/me", token).await;
        assert_eq!(response.status(), 401, "{what}");
        assert_eq!(response.header("www-authenticate"), "Bearer error=\"invalid_token\"", "{what}");
        // The client is not told why.
        assert_eq!(response.json::<Value>()["detail"], "The access token is not valid.", "{what}");
        assert_eq!(send(&client, "/handler", token).await.status(), 401, "{what}");
        assert_eq!(send(&client, "/admin", token).await.status(), 401, "{what}");
    }
    // Two of them, and another scheme.
    let line = format!("Bearer {good}");
    let twice = client.get("/me").header("Authorization", &line).header("Authorization", &line).send().await;
    assert_eq!(twice.status(), 401);
    let basic = client.get("/me").header("Authorization", "Basic dXNlcjpwYXNz").send().await;
    assert_eq!(basic.status(), 401);
    // They were all refused with the keys at hand.
    assert_eq!(provider.key_requests(), 1);
}

#[tokio::test]
async fn clocks_can_differ_a_little() {
    let provider = Provider::start().await;
    let client = client(config(&provider));
    for (name, value) in [("exp", now() - 20), ("nbf", now() + 20)] {
        let token = provider.key().token("RS256", &with(provider.claims(), name, json!(value)));
        assert_eq!(send(&client, "/me", &token).await.status(), 200, "{name}");
    }
    let strict = JwtConfig { leeway: Duration::ZERO, ..config(&provider) };
    let token = provider.key().token("RS256", &with(provider.claims(), "exp", json!(now() - 2)));
    assert_eq!(send(&self::client(strict), "/me", &token).await.status(), 401);
}

#[tokio::test]
async fn roles() {
    let provider = Provider::start().await;
    let client = client(config(&provider));
    let token = |roles: Value| provider.key().token("RS256", &with(provider.claims(), "roles", roles));
    for (roles, status) in [
        (json!(["ADMIN"]), 200),
        (json!(["USER", "ADMIN"]), 200),
        (json!("USER ADMIN"), 200),
        (json!(["USER"]), 403),
        (json!(["admin"]), 403),
        (json!(["ADMINISTRATOR", "NOT-ADMIN", "ADMIN "]), 403),
        (json!([["ADMIN"], {"ADMIN": true}, 1]), 403),
        (json!({"ADMIN": true}), 403),
        (json!(true), 403),
        (Value::Null, 403),
    ] {
        let response = send(&client, "/admin", &token(roles.clone())).await;
        assert_eq!(response.status(), status, "{roles}");
        if status == 403 {
            assert_eq!(response.header("content-type"), "application/problem+json");
        }
    }

    // Where other providers put them.
    let claims = with(provider.claims(), "realm_access", json!({"roles": ["ADMIN"]}));
    let claims = with(claims, "https://example.com/roles", json!(["ADMIN"]));
    let token = provider.key().token("RS256", &claims);
    for (name, status) in [("realm_access.roles", 200), ("https://example.com/roles", 200), ("realm_access.x", 403)] {
        let config = JwtConfig { roles_claim: name.to_string(), ..config(&provider) };
        assert_eq!(send(&self::client(config), "/admin", &token).await.status(), status, "{name}");
    }
}

#[tokio::test]
async fn other_algorithms() {
    let provider = Provider::start().await;
    let (rsa, ec, ed) = (provider.key(), Arc::new(Key::ec("ec")), Arc::new(Key::ed("ed")));
    provider.change(|it| it.keys.extend([ec.clone(), ed.clone()]));
    let algorithms = vec![Algorithm::PS256, Algorithm::ES256, Algorithm::EdDSA];
    let client = client(JwtConfig { algorithms, ..config(&provider) });
    let claims = provider.claims();
    for (key, algorithm, status) in
        [(&rsa, "PS256", 200), (&ec, "ES256", 200), (&ed, "EdDSA", 200), (&rsa, "RS256", 401), (&rsa, "RS512", 401)]
    {
        assert_eq!(send(&client, "/me", &key.token(algorithm, &claims)).await.status(), status, "{algorithm}");
    }
    // Allowed, but not for this key.
    let mixed = rsa.token_with(&json!({"alg": "PS256", "kid": "ec"}), "PS256", &claims);
    assert_eq!(send(&client, "/me", &mixed).await.status(), 401);
}

#[tokio::test]
async fn keys_that_cannot_be_used() {
    let provider = Provider::start().await;
    let shared = b"a secret that everyone can read!".to_vec();
    let encryption = Arc::new(Key::rsa("encryption"));
    provider.change(|it| {
        let mut jwk = encryption.jwk();
        jwk["use"] = json!("enc");
        let oct = json!({"kty": "oct", "kid": "shared", "k": b64(&shared), "alg": "HS256"});
        it.extra_keys = vec![oct, json!({"kty": "NEW", "kid": "future"}), json!("nonsense"), jwk];
    });
    let client = client(config(&provider));
    let claims = provider.claims();
    // They do not spoil the good one, and nobody can sign with the others.
    assert_eq!(send(&client, "/me", &provider.key().token("RS256", &claims)).await.status(), 200);
    let forged = hmac_token(&json!({"alg": "HS256", "kid": "shared"}), &shared, &claims);
    assert_eq!(send(&client, "/me", &forged).await.status(), 401);
    assert_eq!(send(&client, "/me", &encryption.token("RS256", &claims)).await.status(), 401);
    // Without an ID, a token means the only key; if there are two, none.
    let anonymous = provider.key().token_with(&json!({"alg": "RS256"}), "RS256", &claims);
    assert_eq!(send(&client, "/me", &anonymous).await.status(), 200);
    provider.change(|it| it.keys.push(Arc::new(Key::rsa("second"))));
    assert_eq!(send(&self::client(config(&provider)), "/me", &anonymous).await.status(), 401);
}

#[tokio::test]
async fn keys_rotate() {
    let provider = Provider::start().await;
    let min_interval = Duration::from_millis(300);
    let keys = KeyCache { min_interval, ..KeyCache::default() };
    let client = client(JwtConfig { keys, ..config(&provider) });
    let (old, claims) = (provider.key(), provider.claims());
    assert_eq!(send(&client, "/me", &old.token("RS256", &claims)).await.status(), 200);

    let new = Arc::new(Key::rsa("new"));
    provider.change(|it| it.keys.push(new.clone()));
    tokio::time::sleep(min_interval).await;
    // The first tokens with the new key make the application ask, once.
    let token = new.token("RS256", &claims);
    let all: Vec<_> = (0..20)
        .map(|_| {
            let (client, token) = (client.clone(), token.clone());
            tokio::spawn(async move { send(&client, "/me", &token).await.status() })
        })
        .collect();
    for status in all {
        assert_eq!(status.await.unwrap(), 200);
    }
    assert_eq!(provider.key_requests(), 2);
    assert_eq!(send(&client, "/me", &old.token("RS256", &claims)).await.status(), 200);

    // Once the old key is gone there, the next reading takes it away here.
    provider.change(|it| it.keys.retain(|it| it.id == "new"));
    tokio::time::sleep(min_interval).await;
    assert_eq!(send(&client, "/me", &Key::rsa("made-up").token("RS256", &claims)).await.status(), 401);
    assert_eq!(send(&client, "/me", &old.token("RS256", &claims)).await.status(), 401);
    assert_eq!(send(&client, "/me", &token).await.status(), 200);
}

#[tokio::test]
async fn made_up_key_ids_do_not_flood_the_issuer() {
    let provider = Provider::start().await;
    let client = client(config(&provider));
    let claims = provider.claims();
    let forger = Key::rsa("x");
    for at in 0..100 {
        let head = json!({"alg": "RS256", "kid": format!("made-up-{at}")});
        assert_eq!(send(&client, "/me", &forger.token_with(&head, "RS256", &claims)).await.status(), 401);
    }
    assert_eq!(provider.key_requests(), 1);
    assert_eq!(send(&client, "/me", &provider.key().token("RS256", &claims)).await.status(), 200);
}

#[tokio::test]
async fn the_issuer_goes_away() {
    let provider = Provider::start().await;
    provider.change(|it| it.keys_are_down = true);
    let ms = Duration::from_millis;
    let keys = KeyCache { refresh_after: ms(100), keep_for: ms(1500), min_interval: ms(50) };
    let client = client(JwtConfig { keys, ..config(&provider) });
    let token = provider.key().token("RS256", &provider.claims());
    // Nobody can say whether the token is good, which is not the client's fault.
    let response = send(&client, "/me", &token).await;
    assert_eq!(response.status(), 503);
    assert_eq!(response.header("retry-after"), "30");
    tokio::time::sleep(ms(60)).await;
    provider.change(|it| it.keys_are_down = false);
    assert_eq!(send(&client, "/me", &token).await.status(), 200);
    // Old keys do for a while, not forever.
    provider.change(|it| it.keys_are_down = true);
    tokio::time::sleep(ms(200)).await;
    assert_eq!(send(&client, "/me", &token).await.status(), 200);
    assert_eq!(provider.key_requests(), 3);
    tokio::time::sleep(ms(1500)).await;
    assert_eq!(send(&client, "/me", &token).await.status(), 503);
}

#[test]
fn settings() {
    let from = |set: &[(&str, &str)]| {
        JwtConfig::from_variables(|name| set.iter().find(|it| it.0 == name).map(|it| it.1.to_string()))
    };
    let base =
        [("JWT_ISSUER", "https://id.example"), ("JWT_AUDIENCE", "a, b"), ("JWT_JWKS_URL", "https://id.example/k")];
    let config = from(&base).unwrap();
    assert_eq!(config.audiences, ["a", "b"]);
    assert_eq!(config.algorithms, [Algorithm::RS256]);
    for (missing, _) in base {
        let rest: Vec<_> = base.into_iter().filter(|it| it.0 != missing).collect();
        let error = from(&rest).unwrap_err();
        assert!(error.to_string().contains(missing), "{error}");
    }
    for name in ["HS256", "none", "rs256", "RS256,HS256"] {
        let error = from(&[&base[..], &[("JWT_ALGORITHMS", name)]].concat()).unwrap_err();
        assert!(error.to_string().contains("JWT_ALGORITHMS"), "{error}");
    }
    let refused = |change: fn(&mut JwtConfig)| {
        let mut config = config.clone();
        change(&mut config);
        JwtVerifier::new(config).is_err()
    };
    assert!(!refused(|_| ()));
    assert!(refused(|it| it.issuer.clear()));
    assert!(refused(|it| it.audiences.clear()));
    assert!(refused(|it| it.audiences.push(String::new())));
    assert!(refused(|it| it.algorithms.clear()));
    assert!(refused(|it| it.jwks_url = "http://id.example/k".to_string()));
    assert!(refused(|it| it.jwks_url = "https://user:pass@id.example/k".to_string()));
}
