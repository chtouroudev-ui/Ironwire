//! Sessions in a real Redis, shared by several instances.

#[path = "common/browser.rs"]
mod browser;
mod common;

use browser::{Browser, ORIGIN, application_with, config, signs_out_at};
use common::{CLIENT, Provider, now};
use ironwire_redis::testing::TestRedis;
use ironwire_redis::{Redis, RedisConfig, redis};
use ironwire_security::{NewSession, OidcConfig, RedisStore, SessionKey, SessionStore};
use ironwire_test::TestClient;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{RwLock, RwLockReadGuard, watch};

/// Whether the settings of Redis are as they should be, for as long as somebody reads this.
static SETTINGS: RwLock<()> = RwLock::const_new(());

struct World {
    provider: Arc<Provider>,
    test: TestRedis,
    redis: Redis,
    config: OidcConfig,
    _settings: RwLockReadGuard<'static, ()>,
}

impl World {
    async fn new() -> World {
        let _settings = SETTINGS.read().await;
        let (provider, test) = (Provider::start().await, TestRedis::create().await);
        let redis = test.connect().await;
        let end = serde_json::json!({"end_session_endpoint": format!("{}/end", provider.url)});
        provider.change(|it| it.more_metadata = end.as_object().unwrap().clone());
        let config = config(&provider);
        let logout_url = Some(format!("{ORIGIN}/"));
        let config = OidcConfig { session_keys: vec![SessionKey::random()], logout_url, keep_tokens: true, ..config };
        World { provider, test, redis, config, _settings }
    }

    /// An instance of the application, with a connection of its own.
    async fn instance(&self) -> TestClient {
        self.instance_with(&self.test.config).await
    }

    async fn instance_with(&self, config: &RedisConfig) -> TestClient {
        let store = RedisStore::new(Redis::connect(config).await.unwrap()).await.unwrap();
        application_with(self.config.clone(), store).await
    }

    async fn ask<T: redis::FromRedisValue>(&self, command: &str, arguments: &[&str]) -> T {
        ask(&self.redis, command, arguments).await
    }

    /// The key of the only session.
    async fn session(&self) -> String {
        let keys = self.test.keys().await;
        let mut keys = keys.into_iter().filter(|it| it.contains(":session:"));
        let key = keys.next().expect("there is no session");
        assert!(keys.next().is_none(), "there are several sessions");
        key
    }

    /// In how many seconds a session ends, if it is not used and at all.
    async fn ends(&self, key: &str) -> (f64, f64) {
        let (seconds, micros): (f64, f64) = self.ask("TIME", &[]).await;
        let end: f64 = self.ask("HGET", &[key, "end"]).await;
        let left: f64 = self.ask("PTTL", &[key]).await;
        (left / 1000.0, end / 1000.0 - seconds - micros / 1_000_000.0)
    }

    async fn end(self) {
        self.test.remove().await;
    }
}

async fn ask<T: redis::FromRedisValue>(redis: &Redis, command: &str, arguments: &[&str]) -> T {
    redis.run(async |mut it| redis::cmd(command).arg(arguments).query_async(&mut it).await).await.unwrap()
}

fn near(actual: f64, expected: f64) -> bool {
    (expected - 30.0..=expected).contains(&actual)
}

async fn log_out(browser: &mut Browser) -> u16 {
    browser.send("POST", "/logout", &[("Origin", ORIGIN)]).await.status().as_u16()
}

#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn instances_share_sessions() {
    let world = World::new().await;
    let (first, second) = (world.instance().await, world.instance().await);
    let mut browser = Browser::new(&first);
    // It begins at one, and ends at the other.
    let url = browser.login("/login").await;
    let back = browser.authorize(&url).await;
    browser.app = second.clone();
    assert_eq!(browser.get(&back).await.status(), 303);
    browser.app = first.clone();
    assert_eq!(browser.get("/me").await.text(), "user-1");
    // Another sign-in has another ID, and ends the session before.
    let old = browser.clone();
    assert_eq!(browser.sign_in().await.status(), 303);
    assert_ne!(old.cookies["__Host-session"], browser.cookies["__Host-session"]);
    assert_eq!(old.clone().get("/me").await.status(), 401);
    drop((first, second));

    // All instances were stopped, and a new one starts.
    let (third, fourth) = (world.instance().await, world.instance().await);
    browser.app = third;
    assert_eq!(browser.get("/me").await.text(), "user-1");
    assert_eq!(browser.get("/admin").await.status(), browser.clone().get("/admin").await.status());
    // A sign-out at one is one at the other, at once.
    let mut copy = Browser { app: fourth, cookies: browser.cookies.clone() };
    assert_eq!(copy.get("/me").await.status(), 200);
    assert_eq!(log_out(&mut browser).await, 200);
    assert_eq!(copy.get("/me").await.status(), 401);
    world.end().await;
}

#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn one_state_one_session() {
    let world = World::new().await;
    let instances = [world.instance().await, world.instance().await, world.instance().await];
    // So slow that all of them are there at once.
    world.provider.change(|it| it.token_delay = Duration::from_millis(100));
    for round in 1..=5 {
        let mut browser = Browser::new(&instances[0]);
        let url = browser.login("/login").await;
        let back = browser.authorize(&url).await;
        let all: Vec<_> = (0..12)
            .map(|count| {
                let mut copy = Browser { app: instances[count % 3].clone(), cookies: browser.cookies.clone() };
                let back = back.clone();
                tokio::spawn(async move { copy.get(&back).await.status().as_u16() })
            })
            .collect();
        let mut results = Vec::new();
        for one in all {
            results.push(one.await.unwrap());
        }
        results.sort();
        assert_eq!(results, [vec![303], vec![400; 11]].concat());
        assert_eq!(world.provider.token_calls(), round);
    }
    world.end().await;
}

#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn all_sessions_of_a_user_end_everywhere() {
    let world = World::new().await;
    let (first, second) = (world.instance().await, world.instance().await);
    let (mut one, mut two, mut other) = (Browser::new(&first), Browser::new(&second), Browser::new(&second));
    assert_eq!(one.sign_in().await.status(), 303);
    assert_eq!(two.sign_in().await.status(), 303);
    world.provider.change(|it| it.change_claims = Some(Box::new(|it| it["sub"] = "user-2".into())));
    assert_eq!(other.sign_in().await.status(), 303);
    assert_eq!(one.send("POST", "/everywhere", &[("Origin", ORIGIN)]).await.text(), "2");
    assert_eq!(
        (one.get("/me").await.status(), two.get("/me").await.status()),
        (401.try_into().unwrap(), 401.try_into().unwrap())
    );
    assert_eq!(other.get("/me").await.text(), "user-2");
    world.end().await;
}

#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn the_provider_ends_a_session_everywhere() {
    let world = World::new().await;
    let (first, second) = (world.instance().await, world.instance().await);
    let (mut one, mut other) = (Browser::new(&first), Browser::new(&second));
    for (browser, id) in [(&mut one, "one"), (&mut other, "other")] {
        world
            .provider
            .change(|it| it.change_claims = Some(Box::new(move |it| drop(it.insert("sid".into(), id.into())))));
        assert_eq!(browser.sign_in().await.status(), 303);
    }
    let token = world.provider.key().token(
        "RS256",
        &serde_json::json!({
            "iss": world.provider.url, "aud": CLIENT, "iat": now(), "exp": now() + 120, "jti": "a", "sid": "one",
            "events": {"http://schemas.openid.net/event/backchannel-logout": {}},
        }),
    );
    let mut late = Browser::new(&first);
    world.provider.change(|it| it.change_claims = Some(Box::new(|it| drop(it.insert("sid".into(), "one".into())))));
    let url = late.login("/login").await;
    let back = late.authorize(&url).await;
    // It says so to one instance, and it counts at all.
    let response = second.post("/backchannel-logout").body(format!("logout_token={token}")).send().await;
    assert_eq!(response.status(), 200);
    assert_eq!(one.get("/me").await.status(), 401);
    assert_eq!(other.get("/me").await.status(), 200);
    // So does it for a sign-in that is still on its way.
    assert_eq!(late.get(&back).await.status(), 400);
    // The provider gets the ID token back from an instance that did not get it.
    other.app = first;
    let response = other.send("POST", "/logout", &[("Origin", ORIGIN)]).await;
    assert!(signs_out_at(&response).contains("&id_token_hint=ey"), "{}", signs_out_at(&response));
    world.end().await;
}

#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn sessions_end_by_the_clock_of_redis() {
    let world = World::new().await;
    let app = world.instance().await;
    let mut browser = Browser::new(&app);
    assert_eq!(browser.sign_in().await.status(), 303);
    let key = world.session().await;
    let (idle, end) = world.ends(&key).await;
    assert!(near(idle, 3600.0) && near(end, 8.0 * 3600.0), "{idle} {end}");

    // Not each request writes: only one after a tenth of the time.
    world.ask::<()>("EXPIRE", &[&key, "3300"]).await;
    assert_eq!(browser.get("/me").await.status(), 200);
    assert!(near(world.ends(&key).await.0, 3300.0));
    world.ask::<()>("EXPIRE", &[&key, "3200"]).await;
    assert_eq!(browser.get("/me").await.status(), 200);
    assert!(near(world.ends(&key).await.0, 3600.0));

    // Use never moves the end at all.
    let (seconds, _): (u64, u64) = world.ask("TIME", &[]).await;
    world.ask::<()>("HSET", &[&key, "end", &format!("{}", (seconds + 600) * 1000)]).await;
    world.ask::<()>("EXPIRE", &[&key, "60"]).await;
    assert_eq!(browser.get("/me").await.status(), 200);
    let (idle, end) = world.ends(&key).await;
    assert!(near(idle, 600.0) && near(end, 600.0), "{idle} {end}");

    // Too old, even if the key is still there; and too long without use.
    world.ask::<()>("HSET", &[&key, "end", &format!("{}", (seconds - 1) * 1000)]).await;
    assert_eq!(browser.get("/me").await.status(), 401);
    assert_eq!(browser.sign_in().await.status(), 303);
    world.ask::<()>("DEL", &[&key]).await;
    let key = world.session().await;
    world.ask::<()>("PEXPIRE", &[&key, "50"]).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(browser.get("/me").await.status(), 401);
    world.end().await;

    // Without a limit for that.
    let mut world = World::new().await;
    world.config.session_idle = None;
    let app = world.instance().await;
    let mut browser = Browser::new(&app);
    assert_eq!(browser.sign_in().await.status(), 303);
    assert_eq!(browser.get("/me").await.status(), 200);
    let (idle, end) = world.ends(&world.session().await).await;
    assert!((idle - end).abs() < 1.0 && near(end, 8.0 * 3600.0), "{idle} {end}");
    world.end().await;
}

/// That is no sign-out: the browser keeps its session, and can go on later.
#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn redis_goes_away() {
    let world = World::new().await;
    let (login, server) = world.test.config.url.split_once('@').unwrap();
    let (server, database) = server.split_once('/').unwrap();
    let (server, listener) = (server.to_string(), TcpListener::bind("127.0.0.1:0").await.unwrap());
    let url = format!("{login}@{}/{database}", listener.local_addr().unwrap());
    let (is_up, state) = watch::channel(true);
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            if !*state.borrow() {
                continue;
            }
            let (mut state, server) = (state.clone(), server.clone());
            tokio::spawn(async move {
                let mut server = TcpStream::connect(server).await.unwrap();
                tokio::select! {
                    _ = copy_bidirectional(&mut client, &mut server) => {}
                    _ = state.wait_for(|it| !it) => {}
                }
            });
        }
    });
    let config = RedisConfig { url, timeout: Duration::from_millis(300), ..world.test.config.clone() };
    let app = world.instance_with(&config).await;
    let mut browser = Browser::new(&app);
    assert_eq!(browser.sign_in().await.status(), 303);
    let mut late = Browser::new(&app);
    let url = late.login("/login").await;
    let back = late.authorize(&url).await;

    is_up.send_replace(false);
    for _ in 0..3 {
        assert_eq!(browser.get("/me").await.status(), 503);
    }
    assert_eq!(late.get(&back).await.status(), 503);
    assert_eq!(log_out(&mut browser).await, 503);
    // Who has no session needs no Redis.
    assert_eq!(Browser::new(&app).get("/me").await.status(), 401);

    is_up.send_replace(true);
    for _ in 0..100 {
        if browser.get("/me").await.status() == 200 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(browser.get("/me").await.status(), 200);
    assert_eq!(late.get(&back).await.status(), 303);
    assert_eq!(log_out(&mut browser).await, 200);
    assert_eq!(browser.get("/me").await.status(), 401);
    world.end().await;
}

#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn what_is_in_redis_lets_nobody_in() {
    let world = World::new().await;
    world.provider.change(|it| {
        it.token_lifetime = Some(1);
        it.refresh_tokens = Some(Vec::new());
    });
    let app = world.instance().await;
    let mut browser = Browser::new(&app);
    let url = browser.login("/login").await;
    let state = url.split("state=").nth(1).unwrap().split('&').next().unwrap().to_string();
    let mut secrets = vec![state, browser.cookies["__Host-login"].clone()];
    let back = browser.authorize(&url).await;
    assert_eq!(browser.get(&back).await.status(), 303);
    secrets.push(browser.cookies["__Host-session"].clone());
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(browser.get("/token").await.status(), 200);
    assert_eq!(world.provider.token_calls(), 2);
    secrets.extend(world.provider.behaviour.lock().unwrap().secrets.clone());

    let mut all = world.test.keys().await.join(" ");
    let key = world.session().await;
    all.push_str(&world.ask::<Vec<String>>("HGETALL", &[&key]).await.join(" "));
    assert!(all.contains("user-1") && all.contains("login:") && all.contains("session:"), "{all}");
    assert!(secrets.len() > 3);
    for secret in secrets.iter().filter(|it| !it.is_empty()) {
        assert!(!all.contains(secret.as_str()), "{secret:?} is in Redis");
    }
    let hash = key.rsplit(':').next().unwrap();
    for forged in [hash, &format!("session:{hash}"), &key] {
        let mut thief = Browser::new(&app);
        thief.cookies.insert("__Host-session".to_string(), forged.to_string());
        assert_eq!(thief.get("/me").await.status(), 401);
    }
    world.end().await;
}

fn session(key: &str, user: &str, provider: Option<&str>, value: &str) -> NewSession {
    NewSession {
        key: format!("session:{key}"),
        user: format!("user:{user}"),
        provider_session: provider.map(|it| format!("provider:{it}")),
        value: value.to_string(),
        lifetime: Duration::from_secs(60),
        idle: None,
    }
}

#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn what_the_store_keeps() {
    let world = World::new().await;
    let store = RedisStore::new(world.redis.clone()).await.unwrap();
    // A sign-in is remembered for longer than its cookie is good, since the clocks of
    // two machines are never the same.
    let login = || store.use_once("login:0".to_string(), Duration::from_secs(600));
    assert!(login().await.unwrap());
    assert!(!login().await.unwrap());
    let left: u64 = world.ask("TTL", &[&world.redis.key("login:0")]).await;
    assert!((880..=900).contains(&left), "{left}");
    store.remove("login:0").await.unwrap();
    assert!(login().await.unwrap());
    // Other notes last no longer than they should.
    let short = || store.use_once("renewal:1".to_string(), Duration::from_millis(300));
    assert!(short().await.unwrap());
    assert!(!short().await.unwrap());
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(short().await.unwrap());

    // An ID that is there already takes nobody's session over. The same once more is fine.
    store.save(session("1", "a", Some("x"), "one")).await.unwrap();
    store.save(session("1", "a", Some("x"), "one")).await.unwrap();
    assert!(store.save(session("1", "b", None, "other")).await.is_err());
    assert_eq!(store.load("session:1", None).await.unwrap().as_deref(), Some("one"));

    // One that has ended gets no new value, and one that has not does.
    assert!(store.replace("session:1", "new".to_string()).await.unwrap());
    assert_eq!(store.load("session:1", None).await.unwrap().as_deref(), Some("new"));
    assert!(!store.replace("session:none", "late".to_string()).await.unwrap());
    assert_eq!(store.load("session:none", None).await.unwrap(), None);
    let key = world.redis.key("session:1");
    let end: String = world.ask("HGET", &[&key, "end"]).await;
    world.ask::<()>("HSET", &[&key, "end", "1"]).await;
    assert!(!store.replace("session:1", "late".to_string()).await.unwrap());
    world.ask::<()>("HSET", &[&key, "end", &end]).await;

    // All of a user, all of a session of the provider, and no others.
    for (key, user, provider) in [("2", "a", Some("y")), ("3", "a", None), ("4", "b", Some("x")), ("5", "b", None)] {
        store.save(session(key, user, provider, "")).await.unwrap();
    }
    let count = async |set: &str| world.ask::<u64>("ZCARD", &[&world.redis.key(set)]).await;
    assert_eq!((count("user:a").await, count("provider:x").await), (3, 2));
    store.remove("session:3").await.unwrap();
    assert_eq!(count("user:a").await, 2);
    assert_eq!(store.remove_all("provider:x").await.unwrap(), 2);
    assert_eq!(store.remove_all("user:a").await.unwrap(), 1);
    assert_eq!((store.remove_all("user:a").await.unwrap(), store.remove_all("user:none").await.unwrap()), (0, 0));
    assert_eq!((count("user:a").await, count("provider:x").await), (0, 0));
    assert_eq!(world.session().await, world.redis.key("session:5"));

    // A second has more than one moment.
    for one in 0..5 {
        let lifetime = Duration::from_millis(150);
        store.save(NewSession { lifetime, ..session(&format!("short{one}"), "d", None, "") }).await.unwrap();
        assert!(store.load(&format!("session:short{one}"), None).await.unwrap().is_some());
        tokio::time::sleep(Duration::from_millis(190)).await;
        assert!(store.load(&format!("session:short{one}"), None).await.unwrap().is_none());
    }

    // Sessions that have ended do not pile up in the list of their user, and all of this
    // ends by itself.
    store.save(session("long", "c", Some("z"), "")).await.unwrap();
    for count in 0..50 {
        let lifetime = Duration::from_millis(20);
        store.save(NewSession { lifetime, ..session(&format!("old{count}"), "c", Some("z"), "") }).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    store.save(session("6", "c", Some("z"), "")).await.unwrap();
    assert_eq!((count("user:c").await, count("provider:z").await), (2, 2));
    for key in world.test.keys().await {
        let left: i64 = world.ask("PTTL", &[&key]).await;
        assert!((1..=900_000).contains(&left), "{key} {left}");
    }
    assert_eq!(store.remove_all("user:c").await.unwrap(), 2);
    world.end().await;
}

/// Redis is full: it must not make room by forgetting that a sign-in was used.
#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn a_redis_that_forgets() {
    let _alone = SETTINGS.write().await;
    let test = TestRedis::create().await;
    let redis = test.connect().await;
    let is_fine = async |memory: &str, policy: &str| {
        ask::<()>(&redis, "CONFIG", &["SET", "maxmemory", memory, "maxmemory-policy", policy]).await;
        let store = RedisStore::new(redis.clone()).await;
        ask::<()>(&redis, "CONFIG", &["SET", "maxmemory", "0", "maxmemory-policy", "noeviction"]).await;
        store.is_ok()
    };
    assert!(is_fine("0", "allkeys-lru").await);
    assert!(is_fine("400mb", "noeviction").await);
    assert!(!is_fine("400mb", "allkeys-lru").await);
    assert!(!is_fine("400mb", "volatile-ttl").await);
    test.remove().await;
}
