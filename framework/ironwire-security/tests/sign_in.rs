//! Sign-in at a provider, and the sessions.

mod common;
#[path = "common/browser.rs"]
mod browser;

use browser::{Browser, ORIGIN, application, config};
use common::{CLIENT, Key, Provider, b64, hmac_token, now};
use ironwire_security::{Algorithm, KeyCache, MemoryStore, NewSession, Oidc, OidcConfig, SessionStore};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;

#[tokio::test]
async fn signs_in_and_out() {
    let provider = Provider::start().await;
    let app = application(config(&provider)).await;
    let mut browser = Browser::new(&app);
    assert_eq!(browser.get("/me").await.status(), 401);

    let url = browser.login("/login?return_to=/items?page=2").await;
    assert!(url.starts_with(&format!("{}/authorize?", provider.url)));
    let back = browser.authorize(&url).await;
    let response = browser.get(&back).await;
    assert_eq!((response.status().as_u16(), response.header("location")), (303, "/items?page=2"));
    assert_eq!(response.header("cache-control"), "no-store");
    assert_eq!(response.header("referrer-policy"), "no-referrer");
    assert_eq!(browser.cookies.keys().collect::<Vec<_>>(), ["__Host-session"]);
    assert_eq!(browser.get("/me").await.text(), "user-1");
    assert_eq!(browser.get("/email").await.text(), "user@example.com");
    assert_eq!(browser.get("/admin").await.text(), "admin");

    // The provider got what PKCE needs, and the secret in the header only.
    let requests = provider.behaviour.lock().unwrap().token_requests.clone();
    assert_eq!(requests.len(), 1);
    assert!(requests[0]["code_verifier"].len() >= 43);
    assert!(!requests[0].contains_key("client_secret"));

    // After a sign-out, the cookie is worth nothing, wherever it is kept.
    let stolen = browser.clone();
    let response = browser.send("POST", "/logout", &[("Origin", ORIGIN)]).await;
    assert_eq!((response.status().as_u16(), response.header("location")), (303, "/"));
    assert!(browser.cookies.is_empty());
    assert_eq!(browser.get("/me").await.status(), 401);
    assert_eq!(stolen.clone().get("/me").await.status(), 401);
    // A link or an image cannot sign anyone out.
    assert_eq!(browser.get("/logout").await.status(), 405);
}

#[tokio::test]
async fn state_is_checked_and_used_once() {
    let provider = Provider::start().await;
    let app = application(config(&provider)).await;
    let refused = async |browser: &mut Browser, target: &str, what: &str| {
        let response = browser.get(target).await;
        assert_eq!(response.status(), 400, "{what}");
        assert!(browser.cookies.is_empty(), "{what}");
    };

    let mut browser = Browser::new(&app);
    let url = browser.login("/login").await;
    let back = browser.authorize(&url).await;
    let code = back.split(['=', '&']).nth(1).unwrap().to_string();
    let before = browser.clone();
    for (what, target) in [
        ("no state", format!("/callback?code={code}")),
        ("an empty state", format!("/callback?code={code}&state=")),
        ("another state", format!("/callback?code={code}&state={}", "A".repeat(43))),
        ("two states", format!("{back}&state=x")),
    ] {
        let url = browser.login("/login").await;
        browser.authorize(&url).await;
        refused(&mut browser, &target, what).await;
    }
    // The state of one browser in another: somebody is led into the account of
    // an attacker.
    refused(&mut Browser::new(&app), &back, "a browser that did not start").await;
    let mut victim = Browser::new(&app);
    victim.login("/login").await;
    refused(&mut victim, &back, "a browser that started another sign-in").await;
    // None of this reached the provider.
    assert_eq!(provider.behaviour.lock().unwrap().token_requests.len(), 0);

    // The right one works, once, even with the cookies of then.
    let mut browser = before.clone();
    assert_eq!(browser.get(&back).await.status(), 303);
    refused(&mut before.clone(), &back, "a replay").await;
    assert_eq!(provider.behaviour.lock().unwrap().token_requests.len(), 1);
    assert_eq!(browser.get("/me").await.text(), "user-1");

    // Of many at once, one gets in.
    let mut browser = Browser::new(&app);
    let url = browser.login("/login").await;
    let back = browser.authorize(&url).await;
    let all: Vec<_> = (0..20)
        .map(|_| {
            let (mut browser, back) = (browser.clone(), back.clone());
            tokio::spawn(async move { browser.get(&back).await.status().as_u16() })
        })
        .collect();
    let mut statuses = Vec::new();
    for status in all {
        statuses.push(status.await.unwrap());
    }
    statuses.sort();
    assert_eq!((statuses[0], statuses[1]), (303, 400));
}

#[tokio::test]
async fn bad_id_tokens_are_refused() {
    let provider = Provider::start().await;
    let app = application(config(&provider)).await;
    let refused = async |what: &str| {
        let mut browser = Browser::new(&app);
        let response = browser.sign_in().await;
        assert_eq!(response.status(), 401, "{what}");
        assert!(browser.cookies.is_empty(), "{what}");
        assert_eq!(browser.get("/me").await.status(), 401, "{what}");
        // It says nothing that helps to get further.
        assert_eq!(response.json::<Value>()["detail"], "The sign-in failed.", "{what}");
    };

    let old_nonce = Arc::new(std::sync::Mutex::new(Value::Null));
    let seen = old_nonce.clone();
    provider.change(|it| it.change_claims = Some(Box::new(move |it| *seen.lock().unwrap() = it["nonce"].clone())));
    assert_eq!(Browser::new(&app).sign_in().await.status(), 303);
    let old_nonce = old_nonce.lock().unwrap().clone();

    for (what, name, value) in [
        ("another nonce", "nonce", json!("A".repeat(43))),
        ("the nonce of the last sign-in", "nonce", old_nonce),
        ("no nonce", "nonce", Value::Null),
        ("expired", "exp", json!(now() - 5)),
        ("no end", "exp", Value::Null),
        ("from the future", "iat", json!(now() + 3600)),
        ("another issuer", "iss", json!("https://evil.example")),
        ("no issuer", "iss", Value::Null),
        ("another client", "aud", json!("other")),
        ("another client too", "aud", json!([CLIENT, "other"])),
        ("no audience", "aud", Value::Null),
        ("no subject", "sub", Value::Null),
        ("an empty subject", "sub", json!("")),
        ("another access token", "at_hash", json!(b64([0; 16]))),
    ] {
        let change = move |claims: &mut Map<String, Value>| {
            if value.is_null() {
                claims.remove(name);
            } else {
                claims.insert(name.to_string(), value.clone());
            }
        };
        provider.change(|it| it.change_claims = Some(Box::new(change)));
        refused(what).await;
    }
    provider.change(|it| it.change_claims = None);

    let claims_of = |token: &str| -> Value {
        use base64::Engine;
        let claims = token.split('.').nth(1).unwrap();
        serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(claims).unwrap()).unwrap()
    };
    type Change = Box<dyn Fn(String) -> String + Send>;
    let mut changes: Vec<(String, Change)> = vec![
        ("no signature".into(), Box::new(|it| format!("{}.", it.rsplit_once('.').unwrap().0))),
        ("algorithm none".into(), {
            let head = b64(json!({"alg": "none"}).to_string());
            Box::new(move |it| format!("{head}.{}.", it.split('.').nth(1).unwrap()))
        }),
        ("not a token".into(), Box::new(|_| "abc".to_string())),
        ("the key of somebody else".into(), {
            let own = Key::rsa("first");
            Box::new(move |it| own.token("RS256", &claims_of(&it)))
        }),
        // Allowed by OpenID Connect and by this provider, not by us.
        ("the client secret as an HMAC key".into(), {
            let head = json!({"alg": "HS256"});
            Box::new(move |it| hmac_token(&head, common::SECRET.as_bytes(), &claims_of(&it)))
        }),
    ];
    for secret in provider.key().public_forms() {
        let head = json!({"alg": "HS256", "kid": "first"});
        let change = move |it: String| hmac_token(&head, &secret, &claims_of(&it));
        changes.push(("the public key as an HMAC key".into(), Box::new(change)));
    }
    for (what, change) in changes {
        provider.change(|it| it.change_token = Some(change));
        refused(&what).await;
    }
    provider.change(|it| it.change_token = None);

    provider.change(|it| it.signing.1 = "RS512");
    refused("an algorithm that is not allowed").await;
    provider.change(|it| it.signing.1 = "RS256");
    assert_eq!(Browser::new(&app).sign_in().await.status(), 303);
}

#[tokio::test]
async fn the_provider_says_no() {
    let provider = Provider::start().await;
    let app = application(config(&provider)).await;
    for (what, change, status) in [
        ("denied", "error=access_denied&error_description=%3Cscript%3E".to_string(), 401),
        ("an error", "error=server_error".to_string(), 401),
        ("no code", "x=1".to_string(), 401),
        ("a made-up code", "code=abc".to_string(), 401),
    ] {
        let mut browser = Browser::new(&app);
        let url = browser.login("/login").await;
        let back = browser.authorize(&url).await;
        let state = back.split("state=").nth(1).unwrap();
        let response = browser.get(&format!("/callback?{change}&state={state}")).await;
        assert_eq!(response.status(), status, "{what}");
        assert!(!response.text().contains("script"), "{what}");
        assert!(browser.cookies.is_empty(), "{what}");
    }
    // RFC 9207: the answer is from another provider, with a code that is good
    // here. It must not even be tried.
    let tried = provider.behaviour.lock().unwrap().token_requests.len();
    let encoded = provider.url.replace(':', "%3A").replace('/', "%2F");
    for (iss, status) in [("https%3A%2F%2Fevil.example", 401), (&*encoded, 303)] {
        let mut browser = Browser::new(&app);
        let url = browser.login("/login").await;
        let back = browser.authorize(&url).await;
        assert_eq!(browser.get(&format!("{back}&iss={iss}")).await.status(), status, "{iss}");
    }
    assert_eq!(provider.behaviour.lock().unwrap().token_requests.len(), tried + 1);
}

#[tokio::test]
async fn keys_rotate_between_sign_ins() {
    let provider = Provider::start().await;
    let min_interval = Duration::from_millis(100);
    let keys = KeyCache { min_interval, ..KeyCache::default() };
    let app = application(OidcConfig { keys, ..config(&provider) }).await;
    assert_eq!(Browser::new(&app).sign_in().await.status(), 303);
    let new = Arc::new(Key::rsa("new"));
    provider.change(|it| {
        it.keys = vec![new.clone()];
        it.signing = (new.clone(), "RS256");
    });
    tokio::time::sleep(min_interval).await;
    let mut browser = Browser::new(&app);
    assert_eq!(browser.sign_in().await.status(), 303);
    assert_eq!(browser.get("/me").await.text(), "user-1");
}

#[tokio::test]
async fn other_algorithms_for_id_tokens() {
    let provider = Provider::start().await;
    let ec = Arc::new(Key::ec("ec"));
    provider.change(|it| {
        it.keys.push(ec.clone());
        it.signing = (ec.clone(), "ES256");
    });
    let algorithms = vec![Algorithm::ES256];
    let app = application(OidcConfig { algorithms, ..config(&provider) }).await;
    assert_eq!(Browser::new(&app).sign_in().await.status(), 303);
}

#[tokio::test]
async fn goes_back_to_this_application_only() {
    let provider = Provider::start().await;
    let app = application(config(&provider)).await;
    for target in ["https://evil.example/", "//evil.example", "/%5Cevil.example", "/%09/evil.example", "javascript:1"] {
        let mut browser = Browser::new(&app);
        let url = browser.login(&format!("/login?return_to={target}")).await;
        let back = browser.authorize(&url).await;
        assert_eq!(browser.get(&back).await.header("location"), "/", "{target}");
    }
}

#[tokio::test]
async fn requests_of_other_sites() {
    let provider = Provider::start().await;
    let app = application(config(&provider)).await;
    let mut browser = Browser::new(&app);
    assert_eq!(browser.sign_in().await.status(), 303);
    for (headers, status) in [
        (&[][..], 200),
        (&[("Origin", ORIGIN)], 200),
        (&[("Sec-Fetch-Site", "same-origin")], 200),
        (&[("Origin", ORIGIN), ("Sec-Fetch-Site", "same-origin")], 200),
        (&[("Origin", "https://evil.example")], 403),
        (&[("Origin", "https://other.app.example")], 403),
        (&[("Origin", "http://app.example")], 403),
        (&[("Origin", "null")], 403),
        (&[("Sec-Fetch-Site", "cross-site")], 403),
        (&[("Sec-Fetch-Site", "same-site")], 403),
    ] {
        for path in ["/change", "/admin"] {
            assert_eq!(browser.send("POST", path, headers).await.status(), status, "{path} {headers:?}");
        }
    }
    let foreign = [("Origin", "https://evil.example")];
    assert_eq!(browser.send("POST", "/logout", &foreign).await.status(), 403);
    // Still signed in. Reading is fine: the browser keeps the answer from them.
    assert_eq!(browser.send("GET", "/me", &foreign).await.text(), "user-1");
}

#[tokio::test]
async fn sessions_end_and_change() {
    let provider = Provider::start().await;
    let app = application(OidcConfig { session_lifetime: Duration::from_secs(2), ..config(&provider) }).await;
    let mut browser = Browser::new(&app);
    // An ID that somebody has planted is not used.
    let planted = "planted-planted-planted-planted-planted-pla".to_string();
    browser.cookies.insert("__Host-session".to_string(), planted.clone());
    assert_eq!(browser.get("/me").await.status(), 401);
    assert_eq!(browser.sign_in().await.status(), 303);
    let first = browser.clone();
    assert_ne!(first.cookies["__Host-session"], planted);
    // Neither is the one of the last sign-in.
    assert_eq!(browser.sign_in().await.status(), 303);
    assert_ne!(first.cookies["__Host-session"], browser.cookies["__Host-session"]);
    assert_eq!(first.clone().get("/me").await.status(), 401);
    assert_eq!(browser.get("/me").await.status(), 200);
    tokio::time::sleep(Duration::from_millis(2100)).await;
    assert_eq!(browser.get("/me").await.status(), 401);
}

#[tokio::test]
async fn the_store_is_bounded() {
    let store = MemoryStore::new(2);
    let (now, later) = (Duration::ZERO, Duration::from_secs(60));
    let save = |key: &str, lifetime| {
        let (key, user, value) = (key.to_string(), "user:1".to_string(), "value".to_string());
        store.save(NewSession { key, user, provider_session: None, value, lifetime, idle: None })
    };
    let use_once = |key: &str, lifetime| store.use_once(key.to_string(), lifetime);
    assert!(use_once("login:1", later).await.unwrap());
    assert!(!use_once("login:1", later).await.unwrap());
    assert!(use_once("login:2", now).await.unwrap());
    // The expired one makes room, once. None that counts is ever forgotten.
    assert!(use_once("login:3", later).await.unwrap());
    assert!(use_once("login:4", later).await.is_err());
    assert!(!use_once("login:1", later).await.unwrap());
    store.remove("login:3").await.unwrap();
    assert!(use_once("login:4", later).await.unwrap());
    // Sign-ins do not lock out anybody's session.
    save("session:1", later).await.unwrap();
    assert_eq!(store.load("session:1", None).await.unwrap().as_deref(), Some("value"));
    save("session:2", now).await.unwrap();
    assert_eq!(store.load("session:2", None).await.unwrap(), None);
    store.remove("session:1").await.unwrap();
    assert_eq!(store.load("session:1", None).await.unwrap(), None);
}

#[tokio::test]
async fn a_session_that_nobody_uses_ends() {
    let provider = Provider::start().await;
    let seconds = Duration::from_secs;
    let times = |it: OidcConfig| OidcConfig { session_lifetime: seconds(4), session_idle: Some(seconds(2)), ..it };
    let app = application(times(config(&provider))).await;
    let (mut used, mut idle) = (Browser::new(&app), Browser::new(&app));
    assert_eq!(used.sign_in().await.status(), 303);
    assert_eq!(idle.sign_in().await.status(), 303);
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_millis(3000) {
        assert_eq!(used.get("/me").await.status(), 200, "{:?}", start.elapsed());
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert_eq!(idle.get("/me").await.status(), 401);
    // Not for ever, however often it is used.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(used.get("/me").await.status(), 401);
}

#[tokio::test]
async fn all_sessions_of_a_user_end() {
    let provider = Provider::start().await;
    let app = application(config(&provider)).await;
    let (mut one, mut two, mut other) = (Browser::new(&app), Browser::new(&app), Browser::new(&app));
    assert_eq!(one.sign_in().await.status(), 303);
    assert_eq!(two.sign_in().await.status(), 303);
    provider.change(|it| it.change_claims = Some(Box::new(|it| it["sub"] = json!("user-2"))));
    assert_eq!(other.sign_in().await.status(), 303);
    assert_eq!(one.send("POST", "/everywhere", &[("Origin", ORIGIN)]).await.text(), "2");
    for browser in [&mut one, &mut two] {
        assert_eq!(browser.get("/me").await.status(), 401);
    }
    assert_eq!(other.get("/me").await.text(), "user-2");
}

#[tokio::test]
async fn settings() {
    let provider = Provider::start().await;
    let refused = async |change: fn(&mut OidcConfig)| {
        let mut config = config(&provider);
        change(&mut config);
        Oidc::discover(config, MemoryStore::default()).await.is_err()
    };
    assert!(!refused(|_| ()).await);
    assert!(refused(|it| it.client_id.clear()).await);
    assert!(refused(|it| it.algorithms.clear()).await);
    assert!(refused(|it| it.issuer = "http://id.example".to_string()).await);
    // The provider calls itself something else.
    assert!(refused(|it| it.issuer.push('/')).await);
    assert!(refused(|it| it.issuer = it.issuer.replace("127.0.0.1", "localhost")).await);
    assert!(refused(|it| it.redirect_url = "http://app.example/callback".to_string()).await);
    assert!(refused(|it| it.redirect_url = "https://app.example".to_string()).await);
    assert!(refused(|it| it.redirect_url = "https://app.example/login".to_string()).await);
    assert!(refused(|it| it.session_lifetime = Duration::ZERO).await);

    let text = format!("{:?}", config(&provider));
    assert!(!text.contains(common::SECRET), "{text}");
    let base = [("OIDC_ISSUER", "https://id.example"), ("OIDC_CLIENT_ID", "x"), ("OIDC_REDIRECT_URL", "https://a/b")];
    let from = |set: &[(&str, &str)]| {
        OidcConfig::from_variables(|name| set.iter().find(|it| it.0 == name).map(|it| it.1.to_string()))
    };
    assert_eq!(from(&base).unwrap().scopes, ["profile", "email"]);
    assert_eq!(from(&base).unwrap().client_secret, None);
    assert!(from(&base[1..]).is_err());
    let with_keys = |keys: &'static str| from(&[&base[..], &[("SESSION_KEYS", keys)]].concat());
    let (one, two) = ("0123456789abcdef".repeat(4), "fedcba9876543210".repeat(4));
    let both: &'static str = format!("{one}, {two}").leak();
    assert_eq!(with_keys(both).unwrap().session_keys.len(), 2);
    let error = with_keys("hunter2").unwrap_err().to_string();
    assert!(error.contains("SESSION_KEYS") && !error.contains("hunter2"), "{error}");
}
