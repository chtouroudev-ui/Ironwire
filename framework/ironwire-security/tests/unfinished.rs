//! Sign-ins that nobody finishes, and what they leave behind.

#[path = "common/browser.rs"]
mod browser;
mod common;

use browser::{Browser, ORIGIN, application_with, application_within, config};
use common::Provider;
use ironwire_security::{MemoryStore, NewSession, OidcConfig, SessionKey, SessionStore, Stored};
use ironwire_web::StatusCode;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// A store that several applications share.
#[derive(Clone)]
struct Shared(Arc<MemoryStore>);

impl SessionStore for Shared {
    fn save(&self, session: NewSession) -> Stored<'_, ()> {
        self.0.save(session)
    }
    fn load<'a>(&'a self, key: &'a str, idle: Option<Duration>) -> Stored<'a, Option<String>> {
        self.0.load(key, idle)
    }
    fn replace<'a>(&'a self, key: &'a str, value: String) -> Stored<'a, bool> {
        self.0.replace(key, value)
    }
    fn remove_all<'a>(&'a self, whose: &'a str) -> Stored<'a, u64> {
        self.0.remove_all(whose)
    }
    fn remove<'a>(&'a self, key: &'a str) -> Stored<'a, ()> {
        self.0.remove(key)
    }
    fn use_once(&self, key: String, lifetime: Duration) -> Stored<'_, bool> {
        self.0.use_once(key, lifetime)
    }
}

fn address(number: u16) -> SocketAddr {
    let [high, low] = number.to_be_bytes();
    SocketAddr::from(([198, 51, high, low], 40_000))
}

fn state_of(url: &str) -> &str {
    url.split("state=").nth(1).unwrap().split('&').next().unwrap()
}

#[tokio::test]
async fn unfinished_sign_ins_take_no_room() {
    let provider = Provider::start().await;
    let app = application_with(config(&provider), MemoryStore::new(3)).await;
    for count in 0..200 {
        assert_eq!(Browser::new(&app).get("/login").await.status(), 303, "after {count}");
    }
    assert_eq!(Browser::new(&app).sign_in().await.status(), 303);
}

#[tokio::test]
async fn sign_ins_that_fail_take_no_room() {
    let provider = Provider::start().await;
    let app = application_with(config(&provider), MemoryStore::new(3)).await;
    for (count, end) in ["code=made-up", "error=x", "x=1", "code=made-up&iss=https%3A%2F%2Fevil.example"]
        .iter()
        .cycle()
        .take(40)
        .enumerate()
    {
        let mut browser = Browser::new(&app);
        let url = browser.login("/login").await;
        let response = browser.get(&format!("/callback?{end}&state={}", state_of(&url))).await;
        assert_eq!(response.status(), 401, "{end} after {count}");
    }
}

/// The handler is stopped at its time limit, while the provider still thinks
/// about a code that is not good.
#[tokio::test]
async fn a_provider_that_is_slow_to_refuse_takes_no_room() {
    let provider = Provider::start().await;
    provider.change(|it| it.token_delay = Duration::from_millis(1500));
    let app = application_within(config(&provider), MemoryStore::new(1), Duration::from_millis(1000)).await;
    let mut browser = Browser::new(&app);
    let url = browser.login("/login").await;
    let response = browser.get(&format!("/callback?code=made-up&state={}", state_of(&url))).await;
    assert_eq!(response.status(), 503);
    provider.change(|it| it.token_delay = Duration::ZERO);
    let mut last = 0;
    for _ in 0..100 {
        last = Browser::new(&app).sign_in().await.status().as_u16();
        if last == 303 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(last, 303);
}

#[tokio::test]
async fn a_full_store_lets_nobody_in_twice() {
    let provider = Provider::start().await;
    let app = application_with(config(&provider), MemoryStore::new(1)).await;
    let mut browser = Browser::new(&app);
    let url = browser.login("/login").await;
    let back = browser.authorize(&url).await;
    let before = browser.clone();
    assert_eq!(browser.get(&back).await.status(), 303);
    assert_eq!(Browser::new(&app).sign_in().await.status(), 503);
    assert_eq!(before.clone().get(&back).await.status(), 400);
    assert_eq!(browser.get("/me").await.status(), 200);
}

#[tokio::test]
async fn the_cookie_is_sealed_and_short() {
    let provider = Provider::start().await;
    let app = application_with(config(&provider), MemoryStore::default()).await;
    let path = format!("/{}", "p".repeat(499));
    let mut browser = Browser::new(&app);
    let url = browser.login(&format!("/login?return_to={path}")).await;
    let cookie = browser.cookies["__Host-login"].clone();
    assert!(cookie.len() < 1500, "{}", cookie.len());
    assert!(!cookie.contains(state_of(&url)));
    let back = browser.authorize(&url).await;

    let middle = cookie.len() / 2;
    let other = if cookie.as_bytes()[middle] == b'A' { "B" } else { "A" };
    let changed = format!("{}{other}{}", &cookie[..middle], &cookie[middle + 1..]);
    for bad in [changed, cookie[1..].to_string(), "A".repeat(3000), "=".repeat(50)] {
        let mut forger = browser.clone();
        forger.cookies.insert("__Host-login".to_string(), bad);
        assert_eq!(forger.get(&back).await.status(), 400);
    }
    // None of that used it up.
    assert_eq!(browser.get(&back).await.header("location"), path);

    let mut browser = Browser::new(&app);
    let url = browser.login(&format!("/login?return_to={path}p")).await;
    let back = browser.authorize(&url).await;
    assert_eq!(browser.get(&back).await.header("location"), "/");
}

#[tokio::test]
async fn several_instances_share_a_key() {
    let provider = Provider::start().await;
    let store = Shared(Arc::default());
    let start = async |keys: &[&SessionKey], change: fn(&mut OidcConfig)| {
        let mut config = config(&provider);
        config.session_keys = keys.iter().map(|it| (*it).clone()).collect();
        change(&mut config);
        application_with(config, store.clone()).await
    };
    let (old, new) = (SessionKey::random(), SessionKey::random());
    let first = start(&[&old], |_| ()).await;
    let second = start(&[&new, &old], |_| ()).await;
    let third = start(&[&new], |_| ()).await;
    let alone = start(&[], |_| ()).await;
    // Another application with the same key.
    let other = start(&[&old], |it| it.client_id = "other".to_string()).await;

    for (from, to, status) in [
        (&first, &second, 303),
        (&second, &third, 303),
        (&first, &third, 400),
        (&second, &first, 400),
        (&first, &alone, 400),
        (&first, &other, 400),
    ] {
        let mut browser = Browser::new(from);
        let url = browser.login("/login").await;
        let back = browser.authorize(&url).await;
        let before = browser.clone();
        browser.app = to.clone();
        assert_eq!(browser.get(&back).await.status(), status);
        // Once, whichever instance is asked.
        let again = before.clone().get(&back).await.status();
        assert_eq!(again, if status == 303 { 400 } else { 303 });
        if status == 303 {
            browser.app = first.clone();
            assert_eq!(browser.get("/me").await.status(), 200);
            assert_eq!(browser.send("POST", "/logout", &[("Origin", ORIGIN)]).await.status(), 303);
        }
    }
}

#[tokio::test]
async fn a_sign_in_survives_a_short_outage() {
    let provider = Provider::start().await;
    let app = application_with(config(&provider), MemoryStore::default()).await;
    let app = app.from_address(address(1));
    for status in [502, 503, 429] {
        let mut browser = Browser::new(&app);
        let url = browser.login("/login").await;
        let back = browser.authorize(&url).await;
        provider.change(|it| it.token_status = Some(StatusCode::from_u16(status).unwrap()));
        for _ in 0..2 {
            assert_eq!(browser.get(&back).await.status(), 503, "{status}");
        }
        provider.change(|it| it.token_status = None);
        assert_eq!(browser.get(&back).await.status(), 303, "{status}");
    }
    // Not for ever.
    let mut browser = Browser::new(&app);
    let url = browser.login("/login").await;
    let back = browser.authorize(&url).await;
    provider.change(|it| it.token_status = Some(StatusCode::BAD_GATEWAY));
    let before = provider.token_calls();
    for count in 0..8 {
        assert_eq!(browser.clone().get(&back).await.status(), if count < 5 { 503 } else { 400 }, "{count}");
    }
    assert_eq!(provider.token_calls(), before + 5);
}

#[tokio::test]
async fn a_refusal_uses_a_sign_in_up() {
    let provider = Provider::start().await;
    let app = application_with(config(&provider), MemoryStore::default()).await;
    let mut browser = Browser::new(&app);
    let url = browser.login("/login").await;
    let back = browser.authorize(&url).await;
    let target = format!("/callback?code=made-up&state={}", state_of(&url));
    assert_eq!(browser.clone().get(&target).await.status(), 401);
    let before = provider.token_calls();
    for target in [&target, &back] {
        assert_eq!(browser.clone().get(target).await.status(), 400);
    }
    assert_eq!(provider.token_calls(), before);
}

#[tokio::test]
async fn the_provider_is_not_flooded() {
    let provider = Provider::start().await;
    provider.change(|it| it.token_delay = Duration::from_millis(200));
    let app = application_with(config(&provider), MemoryStore::default()).await;
    let mut all = Vec::new();
    for _ in 0..80 {
        let mut browser = Browser::new(&app);
        let url = browser.login("/login").await;
        let target = format!("/callback?code=made-up&state={}", state_of(&url));
        all.push(tokio::spawn(async move { browser.get(&target).await.status().as_u16() }));
    }
    for status in all {
        assert_eq!(status.await.unwrap(), 401);
    }
    let most = provider.token_load[2].load(Ordering::SeqCst);
    assert!((2..=32).contains(&most), "{most}");
}

/// Signs in at this address, with codes that somebody has made up.
async fn flood(app: ironwire_test::TestClient) {
    loop {
        let mut browser = Browser::new(&app);
        let url = browser.login("/login").await;
        browser.get(&format!("/callback?code=made-up&state={}", state_of(&url))).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_address_does_not_keep_the_others_out() {
    let provider = Provider::start().await;
    provider.change(|it| it.token_delay = Duration::from_millis(400));
    let app = application_with(config(&provider), MemoryStore::default()).await;
    let floods: Vec<_> = (0..800).map(|_| tokio::spawn(flood(app.from_address(address(0))))).collect();
    for _ in 0..200 {
        if provider.token_load[2].load(Ordering::SeqCst) >= 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    // The flood alone has its share, and no more.
    assert_eq!(provider.token_load[2].load(Ordering::SeqCst), 4);
    let honest: Vec<_> = (1..=30)
        .map(|number| {
            let app = app.from_address(address(number));
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50 * u64::from(number))).await;
                Browser::new(&app).sign_in().await.status().as_u16()
            })
        })
        .collect();
    for status in honest {
        assert_eq!(status.await.unwrap(), 303);
    }
    floods.iter().for_each(|it| it.abort());
}

#[tokio::test]
async fn behind_a_proxy_all_have_one_address() {
    let provider = Provider::start().await;
    provider.change(|it| it.token_delay = Duration::from_millis(200));
    for (share, most) in [(4, 4..=4), (0, 5..=32)] {
        provider.token_load[2].store(0, Ordering::SeqCst);
        let config = OidcConfig { sign_ins_per_address: share, ..config(&provider) };
        let app = application_with(config, MemoryStore::default()).await.from_address(address(1));
        let all: Vec<_> = (0..40)
            .map(|_| {
                let app = app.clone();
                tokio::spawn(async move { Browser::new(&app).sign_in().await.status().as_u16() })
            })
            .collect();
        for status in all {
            assert_eq!(status.await.unwrap(), 303, "{share}");
        }
        let actual = provider.token_load[2].load(Ordering::SeqCst);
        assert!(most.contains(&actual), "{share}: {actual}");
    }
}
