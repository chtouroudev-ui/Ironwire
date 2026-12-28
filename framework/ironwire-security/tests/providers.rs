//! Several providers, and the ways to sign out at one.

#[path = "common/browser.rs"]
mod browser;
mod common;

use browser::{Browser, ORIGIN, application, application_of, application_with, config, signs_out_at};
use common::{CLIENT, Key, Provider, hmac_token, now};
use ironwire_security::{MemoryStore, NewSession, Oidc, OidcConfig, SessionStore, Stored};
use ironwire_test::{TestClient, TestResponse};
use reqwest::Url;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(30);
const EVENT: &str = "http://schemas.openid.net/event/backchannel-logout";

fn named(provider: &Provider, name: &str) -> OidcConfig {
    let redirect_url = format!("{ORIGIN}/callback/{name}");
    OidcConfig { name: name.to_string(), redirect_url, ..config(provider) }
}

/// Gives the session of its next sign-ins this ID.
fn session_id(provider: &Provider, id: &'static str) {
    provider.change(|it| it.change_claims = Some(Box::new(move |claims| drop(claims.insert("sid".into(), json!(id))))));
}

fn logout_claims(provider: &Provider) -> Value {
    let id = format!("jti-{}", now());
    json!({
        "iss": provider.url, "aud": CLIENT, "iat": now(), "exp": now() + 120, "jti": id, "events": {EVENT: {}},
        "sid": "one", "sub": "user-1",
    })
}

async fn send(app: &TestClient, path: &str, token: &str) -> TestResponse {
    let request = app.post(path).header("content-type", "application/x-www-form-urlencoded");
    request.body(format!("logout_token={token}")).send().await
}

async fn is_signed_in(browser: &mut Browser) -> bool {
    browser.get("/me").await.status() == 200
}

#[tokio::test]
async fn each_provider_has_its_own_users() {
    let (one, other) = (Provider::start().await, Provider::start().await);
    let configs = vec![named(&one, "one"), named(&other, "the-other")];
    let app = application_of(Oidc::discover_all(configs, MemoryStore::default()).await.unwrap(), LIMIT);
    let [mut first, mut second] = [Browser::new(&app), Browser::new(&app)];
    assert_eq!(first.sign_in_at("/login/one").await.status(), 303);
    assert_eq!(second.sign_in_at("/login/the-other").await.status(), 303);
    assert_eq!((one.token_calls(), other.token_calls()), (1, 1));
    // Both have the subject `user-1`, and are not the same user.
    let everywhere = first.send("POST", "/everywhere", &[("Origin", ORIGIN)]).await;
    assert_eq!(everywhere.text(), "1");
    assert!(!is_signed_in(&mut first).await);
    assert!(is_signed_in(&mut second).await);
    assert_eq!(first.get("/login").await.status(), 404);
}

#[tokio::test]
async fn providers_are_not_mixed_up() {
    let (one, other) = (Provider::start().await, Provider::start().await);
    let configs = vec![named(&one, "one"), named(&other, "other")];
    let app = application_of(Oidc::discover_all(configs, MemoryStore::default()).await.unwrap(), LIMIT);
    // A sign-in at one cannot be finished at the path of the other, which would
    // give the code of the one to the other.
    let mut browser = Browser::new(&app);
    let url = browser.login("/login/one").await;
    let back = browser.authorize(&url).await.replace("/callback/one", "/callback/other");
    let response = browser.get(&back).await;
    assert_eq!(response.status(), 400);
    assert_eq!((one.token_calls(), other.token_calls()), (0, 0));

    // One that says who it is has to do so each time.
    let yes = json!({"authorization_response_iss_parameter_supported": true});
    one.change(|it| it.more_metadata = yes.as_object().unwrap().clone());
    let app = application(config(&one)).await;
    assert_eq!(Browser::new(&app).sign_in().await.status(), 401);
    assert_eq!(one.token_calls(), 0);
    one.change(|it| it.names_itself = true);
    assert_eq!(Browser::new(&app).sign_in().await.status(), 303);
    let mut browser = Browser::new(&app);
    let url = browser.login("/login").await;
    let back = browser.authorize(&url).await.replace(&one.url, &other.url);
    assert_eq!(browser.get(&back).await.status(), 401);
}

#[tokio::test]
async fn settings_of_several() {
    let provider = Provider::start().await;
    let refused = async |configs: Vec<OidcConfig>, why: &str| {
        let error = Oidc::discover_all(configs, MemoryStore::default()).await.err().expect(why).to_string();
        assert!(error.contains(why), "{error}");
    };
    let one = || named(&provider, "one");
    refused(vec![], "needs a provider").await;
    refused(vec![one(), config(&provider)], "needs a name").await;
    refused(vec![OidcConfig { name: "One".to_string(), ..one() }], "needs a name").await;
    refused(vec![OidcConfig { name: "a/b".to_string(), ..one() }], "needs a name").await;
    refused(vec![one(), one()], "/login/one is there twice").await;
    let same = OidcConfig { redirect_url: one().redirect_url, ..named(&provider, "two") };
    refused(vec![one(), same], "/callback/one is there twice").await;
    for path in ["/logout", "/login/one", "/backchannel-logout/one"] {
        let taken = OidcConfig { redirect_url: format!("{ORIGIN}{path}"), ..one() };
        refused(vec![taken], "is there twice").await;
    }
    let elsewhere = "https://other.example/callback/two".to_string();
    refused(vec![one(), OidcConfig { redirect_url: elsewhere, ..named(&provider, "two") }], "same site").await;
    let away = OidcConfig { issuer: "http://127.0.0.1:1".to_string(), ..named(&provider, "two") };
    refused(vec![one(), away], "the provider two").await;

    let variables = HashMap::from([
        ("OIDC_PROVIDERS", "google,my-staff"),
        ("OIDC_GOOGLE_ISSUER", "https://google.example"),
        ("OIDC_GOOGLE_CLIENT_ID", "a"),
        ("OIDC_GOOGLE_REDIRECT_URL", "https://app.example/callback/google"),
        ("OIDC_MY_STAFF_ISSUER", "https://staff.example"),
        ("OIDC_MY_STAFF_CLIENT_ID", "b"),
        ("OIDC_MY_STAFF_REDIRECT_URL", "https://app.example/callback/staff"),
        ("OIDC_MY_STAFF_LOGOUT_URL", "https://app.example/"),
        ("OIDC_SCOPES", "for-nobody"),
        ("SESSION_SECONDS", "60"),
    ]);
    let read = |without: &str| {
        let get = |name: &str| variables.get(name).filter(|_| name != without).map(|it| it.to_string());
        OidcConfig::several_from_variables(get)
    };
    let configs = read("").unwrap();
    assert_eq!(configs.iter().map(|it| &*it.name).collect::<Vec<_>>(), ["google", "my-staff"]);
    assert_eq!((&*configs[0].issuer, &*configs[1].client_id), ("https://google.example", "b"));
    assert_eq!((configs[0].logout_url.is_some(), configs[1].logout_url.is_some()), (false, true));
    assert_eq!(configs[1].session_lifetime, Duration::from_secs(60));
    assert!(!configs[0].scopes.contains(&"for-nobody".to_string()));
    let error = read("OIDC_MY_STAFF_ISSUER").unwrap_err().to_string();
    assert!(error.contains("OIDC_MY_STAFF_"), "{error}");
    assert!(read("OIDC_PROVIDERS").is_err());
}

#[tokio::test]
async fn signs_out_at_the_provider_too() {
    let provider = Provider::start().await;
    let with_logout = OidcConfig { logout_url: Some(format!("{ORIGIN}/bye")), ..config(&provider) };
    let error = Oidc::discover(with_logout.clone(), MemoryStore::default()).await.err().unwrap();
    assert!(error.to_string().contains("end_session_endpoint"), "{error}");
    let end = json!({"end_session_endpoint": format!("{}/end?a=b&c='\"<", provider.url)});
    provider.change(|it| it.more_metadata = end.as_object().unwrap().clone());
    let elsewhere = OidcConfig { logout_url: Some("https://other.example/".to_string()), ..with_logout.clone() };
    assert!(Oidc::discover(elsewhere, MemoryStore::default()).await.is_err());

    let app = application(with_logout).await;
    let mut browser = Browser::new(&app);
    browser.sign_in().await;
    // Another site cannot do it.
    let response = browser.send("POST", "/logout", &[("Origin", "https://other.example")]).await;
    assert_eq!(response.status(), 403);
    assert!(is_signed_in(&mut browser).await);
    let stolen = browser.clone();
    let response = browser.send("POST", "/logout", &[("Origin", ORIGIN)]).await;
    assert_eq!(response.header("referrer-policy"), "no-referrer");
    assert_eq!(response.header("cache-control"), "no-store");
    assert!(response.header("content-security-policy").contains("default-src 'none'"));
    assert!(!is_signed_in(&mut stolen.clone()).await);
    let to = Url::parse(&signs_out_at(&response)).unwrap();
    assert!(to.as_str().starts_with(&format!("{}/end?a=b&c=%27%22%3C&", provider.url)), "{to}");
    let query: HashMap<String, String> = to.query_pairs().into_owned().collect();
    assert_eq!(query["client_id"], CLIENT);
    assert_eq!(query["post_logout_redirect_uri"], format!("{ORIGIN}/bye"));
    // It is the ID token, which only the provider gets to see again.
    let secrets = provider.behaviour.lock().unwrap().secrets.clone();
    assert!(secrets.iter().any(|it| query["id_token_hint"].ends_with(it.as_str())));
    assert_eq!(query["id_token_hint"].split('.').count(), 3);

    // Nobody is signed in any more, so nobody has to go there.
    let response = browser.send("POST", "/logout", &[("Origin", ORIGIN)]).await;
    assert_eq!(response.header("location"), "/");

    // A very long one is left out.
    provider.change(|it| {
        it.change_claims = Some(Box::new(|claims| drop(claims.insert("groups".into(), json!("a".repeat(8000))))));
    });
    browser.sign_in().await;
    let response = browser.send("POST", "/logout", &[("Origin", ORIGIN)]).await;
    let to = signs_out_at(&response);
    assert!(to.contains("client_id=") && !to.contains("id_token_hint"));
}

#[tokio::test]
async fn the_provider_ends_a_session() {
    let provider = Provider::start().await;
    let app = application(config(&provider)).await;
    let [mut one, mut other, mut nameless, mut stranger] = [(); 4].map(|_| Browser::new(&app));
    provider.change(|it| it.change_claims = Some(Box::new(|claims| drop(claims.insert("sub".into(), "user-2".into())))));
    stranger.sign_in().await;
    provider.change(|it| it.change_claims = None);
    nameless.sign_in().await;
    session_id(&provider, "one");
    one.sign_in().await;
    session_id(&provider, "other");
    other.sign_in().await;

    // Which user it was is not said, so nothing is known of those without a session
    // of the provider.
    let mut claims = logout_claims(&provider);
    claims["sid"] = json!("none");
    claims.as_object_mut().unwrap().remove("sub");
    let token = provider.key().token("RS256", &claims);
    assert_eq!(send(&app, "/backchannel-logout", &token).await.status(), 200);
    assert!(is_signed_in(&mut one).await && is_signed_in(&mut nameless).await);

    let token = provider.key().token("RS256", &logout_claims(&provider));
    let response = send(&app, "/backchannel-logout", &token).await;
    assert_eq!((response.status().as_u16(), response.text()), (200, ""));
    assert_eq!(response.header("cache-control"), "no-store");
    assert!(!is_signed_in(&mut one).await);
    // It could be the one of which the provider did not say to which it belongs.
    assert!(!is_signed_in(&mut nameless).await);
    assert!(is_signed_in(&mut other).await && is_signed_in(&mut stranger).await);
    // It may come twice, and ends nothing that began since.
    provider.change(|it| it.change_claims = None);
    nameless.sign_in().await;
    assert_eq!(send(&app, "/backchannel-logout", &token).await.status(), 200);
    assert!(is_signed_in(&mut nameless).await && is_signed_in(&mut other).await);

    // Without a session, all of the user, but only once.
    let mut claims = logout_claims(&provider);
    claims.as_object_mut().unwrap().remove("sid");
    claims["jti"] = json!("another");
    let token = provider.key().token("RS256", &claims);
    assert_eq!(send(&app, "/backchannel-logout", &token).await.status(), 200);
    assert!(!is_signed_in(&mut other).await && !is_signed_in(&mut nameless).await);
    assert!(is_signed_in(&mut stranger).await);
    nameless.sign_in().await;
    assert_eq!(send(&app, "/backchannel-logout", &token).await.status(), 200);
    assert!(is_signed_in(&mut nameless).await);
}

#[tokio::test]
async fn bad_logout_tokens_are_refused() {
    let provider = Provider::start().await;
    let app = application(config(&provider)).await;
    session_id(&provider, "one");
    let mut browser = Browser::new(&app);
    browser.sign_in().await;
    let good = logout_claims(&provider);
    let key = provider.key();
    let with = |name: &str, value: Value| {
        let mut claims = good.clone();
        claims[name] = value;
        key.token("RS256", &claims)
    };
    let without = |names: &[&str]| {
        let mut claims = good.clone();
        names.iter().for_each(|it| drop(claims.as_object_mut().unwrap().remove(*it)));
        key.token("RS256", &claims)
    };
    let head = |typ: &str| json!({"typ": typ, "alg": "RS256", "kid": key.id});
    let hmac = json!({"typ": "logout+jwt", "alg": "HS256", "kid": key.id});
    let stranger = Key::rsa(&key.id);
    let all = [
        ("nothing", String::new()),
        ("no token", "a.b.c".to_string()),
        ("another issuer", with("iss", json!("https://other.example"))),
        ("another client", with("aud", json!("other"))),
        ("an old one", with("exp", json!(now() - 100))),
        ("no end", without(&["exp"])),
        ("no time", without(&["iat"])),
        ("from the future", with("iat", json!(now() + 600))),
        ("no ID", without(&["jti"])),
        ("no event", without(&["events"])),
        ("another event", with("events", json!({"https://example.com/other": {}}))),
        ("an event that is no object", with("events", json!({EVENT: true}))),
        ("a nonce, as in an ID token", with("nonce", json!("a"))),
        ("nobody", without(&["sid", "sub"])),
        ("a session that is no text", with("sid", json!(1))),
        ("an empty session", with("sid", json!(""))),
        ("an access token", key.token_with(&head("at+jwt"), "RS256", &good)),
        ("the key of somebody else", stranger.token("RS256", &good)),
        ("the secret as a key", hmac_token(&hmac, common::SECRET.as_bytes(), &good)),
        ("no signature", format!("{}.", key.token("RS256", &good).rsplit_once('.').unwrap().0)),
    ];
    for (what, token) in all {
        let response = send(&app, "/backchannel-logout", &token).await;
        assert_eq!(response.status(), 400, "{what}");
        assert_eq!(response.header("cache-control"), "no-store", "{what}");
        assert!(!token.is_empty() || !response.text().contains("sid"), "{what}");
        assert!(is_signed_in(&mut browser).await, "{what}");
    }
    let twice = format!("{0}&logout_token={0}", key.token("RS256", &good));
    assert_eq!(send(&app, "/backchannel-logout", &twice).await.status(), 400);
    assert_eq!(app.get("/backchannel-logout").send().await.status(), 405);
    assert!(is_signed_in(&mut browser).await);
    let right = key.token_with(&head("logout+jwt"), "RS256", &good);
    assert_eq!(send(&app, "/backchannel-logout", &right).await.status(), 200);
    assert!(!is_signed_in(&mut browser).await);
}

/// Fails when it is told to, and waits before it saves a session.
#[derive(Clone, Default)]
struct Slow {
    store: Arc<MemoryStore>,
    is_away: Arc<AtomicBool>,
    wait: Duration,
}

impl Slow {
    fn check(&self) -> Result<(), ironwire_web::BoxError> {
        if self.is_away.load(Ordering::SeqCst) { Err("away".into()) } else { Ok(()) }
    }
}

impl SessionStore for Slow {
    fn save(&self, session: NewSession) -> Stored<'_, ()> {
        Box::pin(async move {
            tokio::time::sleep(self.wait).await;
            self.store.save(session).await
        })
    }
    fn load<'a>(&'a self, key: &'a str, idle: Option<Duration>) -> Stored<'a, Option<String>> {
        self.store.load(key, idle)
    }
    fn remove<'a>(&'a self, key: &'a str) -> Stored<'a, ()> {
        self.store.remove(key)
    }
    fn replace<'a>(&'a self, key: &'a str, value: String) -> Stored<'a, bool> {
        self.store.replace(key, value)
    }
    fn remove_all<'a>(&'a self, whose: &'a str) -> Stored<'a, u64> {
        Box::pin(async move {
            self.check()?;
            self.store.remove_all(whose).await
        })
    }
    fn use_once(&self, key: String, lifetime: Duration) -> Stored<'_, bool> {
        self.store.use_once(key, lifetime)
    }
}

#[tokio::test]
async fn a_session_that_ends_before_it_begins() {
    let provider = Provider::start().await;
    let store = Slow { wait: Duration::from_millis(400), ..Slow::default() };
    let app = application_with(config(&provider), store).await;
    session_id(&provider, "one");
    let mut browser = Browser::new(&app);
    let url = browser.login("/login").await;
    let back = browser.authorize(&url).await;
    let mut late = browser.clone();
    let signing_in = tokio::spawn(async move { (late.get(&back).await.status(), late) });
    tokio::time::sleep(Duration::from_millis(150)).await;
    let token = provider.key().token("RS256", &logout_claims(&provider));
    assert_eq!(send(&app, "/backchannel-logout", &token).await.status(), 200);
    let (status, mut late) = signing_in.await.unwrap();
    assert_eq!(status, 400);
    assert!(late.cookies.is_empty());
    assert!(!is_signed_in(&mut late).await);
    // The next sign-in has another session there.
    session_id(&provider, "two");
    assert_eq!(browser.sign_in().await.status(), 303);
    assert!(is_signed_in(&mut browser).await);
}

#[tokio::test]
async fn a_logout_can_be_sent_again() {
    let provider = Provider::start().await;
    let store = Slow::default();
    let app = application_with(config(&provider), store.clone()).await;
    session_id(&provider, "one");
    let mut everywhere = logout_claims(&provider);
    everywhere.as_object_mut().unwrap().remove("sid");
    for claims in [everywhere, logout_claims(&provider)] {
        let mut browser = Browser::new(&app);
        browser.sign_in().await;
        let token = provider.key().token("RS256", &claims);
        store.is_away.store(true, Ordering::SeqCst);
        assert_eq!(send(&app, "/backchannel-logout", &token).await.status(), 503);
        store.is_away.store(false, Ordering::SeqCst);
        assert!(is_signed_in(&mut browser).await);
        assert_eq!(send(&app, "/backchannel-logout", &token).await.status(), 200);
        assert!(!is_signed_in(&mut browser).await);
    }
    // Without the keys of the provider, nobody knows whether a token is right.
    let provider = Provider::start().await;
    let app = application(config(&provider)).await;
    provider.change(|it| it.keys_are_down = true);
    let token = provider.key().token("RS256", &logout_claims(&provider));
    assert_eq!(send(&app, "/backchannel-logout", &token).await.status(), 503);
}
