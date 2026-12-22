//! The access tokens of users who signed in in a browser, and their renewal.

#[path = "common/browser.rs"]
mod browser;
mod common;

use browser::{Browser, ORIGIN, application, application_with, application_within, config};
use common::Provider;
use ironwire_security::{MemoryStore, NewSession, OidcConfig, SessionKey, SessionStore, Stored};
use ironwire_web::StatusCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A provider whose access tokens last this long, with refresh tokens.
async fn provider(lifetime: u64) -> Arc<Provider> {
    let provider = Provider::start().await;
    provider.change(|it| {
        it.token_lifetime = Some(lifetime);
        it.refresh_tokens = Some(Vec::new());
    });
    provider
}

fn keeping(provider: &Provider) -> OidcConfig {
    OidcConfig { keep_tokens: true, ..config(provider) }
}

async fn wait(milliseconds: u64) {
    tokio::time::sleep(Duration::from_millis(milliseconds)).await;
}

/// Shared by several instances. Remembers the keys of its sessions.
#[derive(Clone, Default)]
struct Shared {
    store: Arc<MemoryStore>,
    keys: Arc<Mutex<Vec<String>>>,
    /// How long the right to renew was given for.
    rights: Arc<Mutex<Vec<Duration>>>,
    /// Whether it takes for ever to keep other tokens.
    is_stuck: bool,
    /// How often to fail to do so.
    failures: Arc<AtomicUsize>,
    /// How long the database takes to say who may renew.
    wait: Duration,
}

impl SessionStore for Shared {
    fn save(&self, session: NewSession) -> Stored<'_, ()> {
        self.keys.lock().unwrap().push(session.key.clone());
        self.store.save(session)
    }
    fn load<'a>(&'a self, key: &'a str, idle: Option<Duration>) -> Stored<'a, Option<String>> {
        self.store.load(key, idle)
    }
    fn replace<'a>(&'a self, key: &'a str, value: String) -> Stored<'a, bool> {
        if self.is_stuck {
            return Box::pin(std::future::pending());
        }
        let fail = |it: usize| it.checked_sub(1);
        if self.failures.try_update(Ordering::SeqCst, Ordering::SeqCst, fail).is_ok() {
            return Box::pin(async { Err("away".into()) });
        }
        self.store.replace(key, value)
    }
    fn remove<'a>(&'a self, key: &'a str) -> Stored<'a, ()> {
        self.store.remove(key)
    }
    fn remove_all<'a>(&'a self, whose: &'a str) -> Stored<'a, u64> {
        self.store.remove_all(whose)
    }
    fn use_once(&self, key: String, lifetime: Duration) -> Stored<'_, bool> {
        Box::pin(async move {
            if key.starts_with("renewal:") {
                self.rights.lock().unwrap().push(lifetime);
                tokio::time::sleep(self.wait).await;
            }
            self.store.use_once(key, lifetime).await
        })
    }
}

#[tokio::test]
async fn a_token_is_renewed_shortly_before_its_end() {
    let provider = provider(6).await;
    let app = application(keeping(&provider)).await;
    let mut browser = Browser::new(&app);
    assert_eq!(browser.get("/token").await.status(), 401);
    browser.sign_in().await;
    let first = browser.get("/token").await.text().to_string();
    assert!(provider.behaviour.lock().unwrap().secrets.contains(&first));
    assert_eq!(browser.get("/token").await.text(), first);
    assert_eq!(provider.token_calls(), 1);
    let mut tokens = vec![first];
    // Each time with the refresh token that came with the last one.
    for round in 1..=3 {
        wait(4200).await;
        let token = browser.get("/token").await.text().to_string();
        assert!(!tokens.contains(&token), "{round}");
        assert_eq!(browser.get("/token").await.text(), token);
        assert_eq!(provider.token_calls(), 1 + round);
        tokens.push(token);
    }
    // Without a word from the provider, the user is who they were.
    assert_eq!(browser.get("/admin").await.status(), 200);

    // A page of another site cannot make the application use it.
    let response = browser.send("POST", "/token", &[("Origin", "https://other.example")]).await;
    assert_eq!(response.status(), 403);
    assert_eq!(browser.send("POST", "/token", &[("Origin", ORIGIN)]).await.status(), 200);
}

#[tokio::test]
async fn one_renewal_for_all() {
    let provider = provider(3).await;
    let store = Shared::default();
    let config = OidcConfig { session_keys: vec![SessionKey::random()], ..keeping(&provider) };
    let apps = [
        application_with(config.clone(), store.clone()).await,
        application_with(config.clone(), store.clone()).await,
        application_with(config, store).await,
    ];
    let mut browser = Browser::new(&apps[0]);
    browser.sign_in().await;
    let old = browser.get("/token").await.text().to_string();
    provider.change(|it| {
        it.token_delay = Duration::from_millis(300);
        it.token_lifetime = Some(300);
    });
    wait(3100).await;
    let all: Vec<_> = (0..60)
        .map(|count| {
            let mut copy = Browser { app: apps[count % 3].clone(), cookies: browser.cookies.clone() };
            tokio::spawn(async move { copy.get("/token").await.text().to_string() })
        })
        .collect();
    let mut tokens = Vec::new();
    for one in all {
        tokens.push(one.await.unwrap());
    }
    tokens.dedup();
    assert_eq!(tokens.len(), 1);
    assert!(tokens[0].len() == old.len() && tokens[0] != old);
    assert_eq!(provider.token_calls(), 2);
    assert_eq!(browser.get("/me").await.status(), 200);
}

#[tokio::test]
async fn a_refresh_token_can_stay_the_same() {
    let provider = provider(1).await;
    provider.change(|it| it.refresh_tokens_stay = true);
    let app = application(keeping(&provider)).await;
    let mut browser = Browser::new(&app);
    browser.sign_in().await;
    for round in 1..=3 {
        wait(1100).await;
        assert_eq!(browser.get("/token").await.status(), 200, "{round}");
        assert_eq!(provider.token_calls(), 1 + round);
    }
}

/// It read the old tokens, and may renew them when another one is done with that.
#[tokio::test]
async fn an_instance_that_comes_late_takes_the_new_ones() {
    let provider = provider(1).await;
    let store = Shared::default();
    let config = OidcConfig { session_keys: vec![SessionKey::random()], ..keeping(&provider) };
    let fast = application_with(config.clone(), store.clone()).await;
    let slow = application_with(config, Shared { wait: Duration::from_millis(500), ..store }).await;
    let mut browser = Browser::new(&fast);
    browser.sign_in().await;
    provider.change(|it| it.token_lifetime = Some(300));
    wait(1100).await;
    let mut copy = Browser { app: slow, cookies: browser.cookies.clone() };
    let late = tokio::spawn(async move { copy.get("/token").await.text().to_string() });
    wait(100).await;
    let token = browser.get("/token").await.text().to_string();
    assert_eq!(late.await.unwrap(), token);
    assert_eq!(provider.token_calls(), 2);
}

#[tokio::test]
async fn a_refusal_ends_the_session() {
    let provider = provider(1).await;
    let app = application(keeping(&provider)).await;
    let mut browser = Browser::new(&app);
    browser.sign_in().await;
    wait(1100).await;
    provider.change(|it| it.refresh_tokens = Some(Vec::new()));
    assert_eq!(browser.get("/me").await.status(), 200);
    assert_eq!(browser.get("/token").await.status(), 401);
    assert_eq!(browser.get("/me").await.status(), 401);
}

#[tokio::test]
async fn a_provider_that_is_away_ends_nothing() {
    // To renew after 4 of them, or up to one before that, since whole seconds count.
    let provider = provider(6).await;
    let app = application(keeping(&provider)).await;
    let mut browser = Browser::new(&app);
    browser.sign_in().await;
    let first = browser.get("/token").await.text().to_string();
    provider.change(|it| it.token_status = Some(StatusCode::BAD_GATEWAY));
    wait(4200).await;
    // It is still good for a moment.
    assert_eq!(browser.get("/token").await.text(), first);
    assert_eq!(provider.token_calls(), 2);
    wait(1900).await;
    assert_eq!(browser.get("/token").await.status(), 503);
    assert_eq!(browser.get("/me").await.status(), 200);
    provider.change(|it| it.token_status = None);
    // A failure is that of all requests for a second.
    wait(1100).await;
    let second = browser.get("/token").await;
    assert_eq!(second.status(), 200);
    assert_ne!(second.text(), first);
}

/// They all come at once: the provider hears of it once, and nobody waits for the
/// others one after the other.
#[tokio::test]
async fn one_failure_for_all() {
    // To renew after 8 of them, or up to one before that.
    let provider = provider(12).await;
    let app = application(keeping(&provider)).await;
    let mut browser = Browser::new(&app);
    browser.sign_in().await;
    let first = browser.get("/token").await.text().to_string();
    provider.change(|it| {
        it.token_status = Some(StatusCode::BAD_GATEWAY);
        it.token_delay = Duration::from_secs(1);
    });
    let all = async || {
        let start = Instant::now();
        let ask = [(); 8].map(|_| {
            let mut copy = browser.clone();
            tokio::spawn(async move {
                let response = copy.get("/token").await;
                (response.status().as_u16(), response.text().to_string(), start.elapsed().as_millis())
            })
        });
        let mut answers = Vec::new();
        for one in ask {
            answers.push(one.await.unwrap());
        }
        answers
    };
    // To be renewed, and still good: one asks for a new one, the others go on.
    wait(8100).await;
    let answers = all().await;
    assert!(answers.iter().all(|it| it.0 == 200 && it.1 == first), "{answers:?}");
    assert_eq!(answers.iter().filter(|it| it.2 < 500).count(), 7, "{answers:?}");
    assert_eq!(provider.token_calls(), 2);
    // Nor does one that comes right after that ask again.
    let answers = all().await;
    assert!(answers.iter().all(|it| it.0 == 200 && it.2 < 500), "{answers:?}");
    assert_eq!(provider.token_calls(), 2);

    // It has ended: there is one question, and one answer.
    wait(3100).await;
    let answers = all().await;
    assert!(answers.iter().all(|it| it.0 == 503 && it.2 < 1600), "{answers:?}");
    assert_eq!(provider.token_calls(), 3);
    // Later, it asks again.
    provider.change(|it| (it.token_status, it.token_delay) = (None, Duration::ZERO));
    wait(1100).await;
    assert_eq!(browser.clone().get("/token").await.status(), 200);
}

/// Another instance is at it, and the old token is still good.
#[tokio::test]
async fn nobody_waits_for_another_instance_without_need() {
    let provider = provider(8).await;
    let store = Shared::default();
    let app = application_with(keeping(&provider), store.clone()).await;
    let mut browser = Browser::new(&app);
    browser.sign_in().await;
    let first = browser.get("/token").await.text().to_string();
    wait(6100).await;
    let session = store.keys.lock().unwrap()[0].clone();
    assert!(store.use_once(format!("renewal:{session}"), Duration::from_secs(5)).await.unwrap());
    let start = Instant::now();
    assert_eq!(browser.get("/token").await.text(), first);
    assert!(start.elapsed().as_millis() < 300, "{:?}", start.elapsed());
    assert_eq!(provider.token_calls(), 1);
}

/// The provider has taken the old refresh token for the last time.
#[tokio::test]
async fn new_tokens_are_kept_if_the_store_fails_for_a_moment() {
    let provider = provider(1).await;
    let store = Shared::default();
    let app = application_with(keeping(&provider), store.clone()).await;
    let mut browser = Browser::new(&app);
    browser.sign_in().await;
    for failures in [1, 3] {
        wait(1100).await;
        store.failures.store(failures, Ordering::SeqCst);
        assert_eq!(browser.get("/token").await.status(), 200, "{failures}");
    }
    assert_eq!(provider.token_calls(), 3);
    // It does not try for ever.
    wait(1100).await;
    store.failures.store(1000, Ordering::SeqCst);
    let start = Instant::now();
    assert_eq!(browser.get("/token").await.status(), 503);
    assert!((3000..9000).contains(&start.elapsed().as_millis()), "{:?}", start.elapsed());

    // And a request does not wait for ever: another one gets its turn.
    let app = application_with(keeping(&provider), Shared { is_stuck: true, ..Shared::default() }).await;
    let mut browser = Browser::new(&app);
    browser.sign_in().await;
    wait(1100).await;
    let start = Instant::now();
    assert_eq!(browser.get("/token").await.status(), 503);
    assert!((9000..12000).contains(&start.elapsed().as_millis()), "{:?}", start.elapsed());
}

#[tokio::test]
async fn without_a_refresh_token_it_lasts_until_its_end() {
    let provider = Provider::start().await;
    provider.change(|it| it.token_lifetime = Some(2));
    let app = application(keeping(&provider)).await;
    let mut browser = Browser::new(&app);
    browser.sign_in().await;
    assert_eq!(browser.get("/token").await.status(), 200);
    wait(2100).await;
    assert_eq!(browser.get("/token").await.status(), 401);
    assert_eq!(browser.get("/me").await.status(), 200);
    assert_eq!(provider.token_calls(), 1);

    // Nobody asked to keep them.
    let store = Shared::default();
    let app = application_with(config(&provider), store.clone()).await;
    let mut browser = Browser::new(&app);
    browser.sign_in().await;
    assert_eq!(browser.get("/token").await.status(), 401);
    let key = store.keys.lock().unwrap()[0].clone();
    let value = store.load(&key, None).await.unwrap().unwrap();
    assert!(value.contains("\"tokens\":null"), "{value}");
}

#[tokio::test]
async fn the_user_can_change_but_not_become_another() {
    let provider = provider(1).await;
    let app = application(keeping(&provider)).await;
    let mut browser = Browser::new(&app);
    browser.sign_in().await;
    assert_eq!(browser.get("/admin").await.status(), 200);
    provider.change(|it| it.renewed_claims = Some(Box::new(|_| {})));
    wait(1100).await;
    assert_eq!(browser.get("/token").await.status(), 200);
    assert_eq!(browser.get("/email").await.text(), "new@example.com");
    assert_eq!(browser.get("/admin").await.status(), 403);

    for (name, value) in [("sub", "user-2"), ("aud", "other"), ("iss", "https://other.example")] {
        provider.change(|it| {
            it.renewed_claims = Some(Box::new(move |claims| drop(claims.insert(name.into(), value.into()))));
        });
        let mut browser = Browser::new(&app);
        browser.sign_in().await;
        wait(1100).await;
        assert_eq!(browser.get("/token").await.status(), 401, "{name}");
        assert_eq!(browser.get("/me").await.status(), 401, "{name}");
    }
}

#[tokio::test]
async fn nothing_is_lost_or_brought_back() {
    let provider = provider(1).await;
    let app = application_within(keeping(&provider), MemoryStore::default(), Duration::from_millis(200)).await;
    let mut browser = Browser::new(&app);
    browser.sign_in().await;
    provider.change(|it| it.token_delay = Duration::from_millis(300));
    wait(1100).await;
    // The time for the request is over while the provider gives out new tokens.
    assert_eq!(browser.get("/token").await.status(), 503);
    wait(300).await;
    assert_eq!(provider.token_calls(), 2);
    provider.change(|it| it.token_delay = Duration::ZERO);
    wait(1000).await;
    assert_eq!(browser.get("/token").await.status(), 200);

    // The user signs out meanwhile.
    let app = application(keeping(&provider)).await;
    let mut browser = Browser::new(&app);
    browser.sign_in().await;
    provider.change(|it| it.token_delay = Duration::from_millis(300));
    wait(1100).await;
    let mut copy = browser.clone();
    let late = tokio::spawn(async move { (copy.get("/token").await.status(), copy.get("/me").await.status()) });
    wait(100).await;
    assert_eq!(browser.send("POST", "/logout", &[("Origin", ORIGIN)]).await.status(), 303);
    let (token, me) = late.await.unwrap();
    assert_eq!((token.as_u16(), me.as_u16()), (401, 401));
}

#[tokio::test]
async fn an_instance_that_was_killed_holds_up_nobody_for_long() {
    let provider = provider(1).await;
    let store = Shared::default();
    let app = application_with(keeping(&provider), store.clone()).await;
    let mut browser = Browser::new(&app);
    browser.sign_in().await;
    wait(1100).await;
    let session = store.keys.lock().unwrap()[0].clone();
    // It said that it renews the tokens, and never came back.
    assert!(store.use_once(format!("renewal:{session}"), Duration::from_millis(700)).await.unwrap());
    let start = Instant::now();
    assert_eq!(browser.get("/token").await.status(), 200);
    assert!((600..3000).contains(&start.elapsed().as_millis()), "{:?}", start.elapsed());
    // To read the session, 5 seconds; three requests to the provider, 10 each; to keep
    // the new tokens, 10. A renewal that is still on its way has the right to it.
    let rights = store.rights.lock().unwrap().clone();
    assert!(rights[1..].iter().all(|it| it.as_secs() == 45), "{rights:?}");
    // Each one gives the right back.
    assert!(store.use_once(format!("renewal:{session}"), Duration::from_secs(1)).await.unwrap());
}
