//! Sessions in a real PostgreSQL, shared by several instances.

#[path = "common/browser.rs"]
mod browser;
mod common;

use browser::{Browser, ORIGIN, application_with, config, signs_out_at};
use common::{CLIENT, Provider, now};
use ironwire_data::sea_orm_migration::prelude::*;
use ironwire_data::testing::TestDatabase;
use ironwire_data::{DataConfig, Database, sqlx};
use ironwire_security::{NewSession, OidcConfig, PostgresStore, SessionKey, SessionStore, session_migrations};
use ironwire_test::TestClient;
use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        session_migrations()
    }
}

/// The application as it was before providers could end sessions.
struct Before;

#[async_trait::async_trait]
impl MigratorTrait for Before {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        session_migrations().into_iter().take(1).collect()
    }
}

struct World {
    provider: Arc<Provider>,
    test: TestDatabase,
    db: Database,
    config: OidcConfig,
}

impl World {
    async fn new() -> World {
        let (provider, test) = (Provider::start().await, TestDatabase::create().await);
        let db = test.connect().await;
        db.migrate::<Migrator>().await.unwrap();
        let end = serde_json::json!({"end_session_endpoint": format!("{}/end", provider.url)});
        provider.change(|it| it.more_metadata = end.as_object().unwrap().clone());
        let config = config(&provider);
        let logout_url = Some(format!("{ORIGIN}/"));
        let config = OidcConfig { session_keys: vec![SessionKey::random()], logout_url, keep_tokens: true, ..config };
        World { provider, test, db, config }
    }

    /// An instance of the application, with connections of its own.
    async fn instance(&self) -> TestClient {
        let config = DataConfig { pool_timeout: Duration::from_secs(3), ..self.test.config.clone() };
        let store = PostgresStore::new(Database::connect(&config).await.unwrap());
        application_with(self.config.clone(), store).await
    }

    async fn run(&self, sql: &'static str) -> u64 {
        sqlx::query(sql).execute(self.db.pool()).await.unwrap().rows_affected()
    }

    async fn text(&self, sql: &'static str) -> String {
        sqlx::query_scalar(sql).fetch_one(self.db.pool()).await.unwrap()
    }

    /// In how many seconds the only session ends, if it is not used and at all.
    async fn ends(&self) -> (f64, f64) {
        let sql = "SELECT extract(epoch FROM ends_at - now())::float8, extract(epoch FROM expires_at - now())::float8
            FROM ironwire_sessions WHERE user_key IS NOT NULL";
        sqlx::query_as(sql).fetch_one(self.db.pool()).await.unwrap()
    }

    async fn end(self) {
        self.db.close().await;
        self.test.remove().await;
    }
}

fn near(actual: f64, expected: f64) -> bool {
    (expected - 30.0..=expected).contains(&actual)
}

async fn log_out(browser: &mut Browser) -> u16 {
    browser.send("POST", "/logout", &[("Origin", ORIGIN)]).await.status().as_u16()
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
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
#[ignore = "needs PostgreSQL"]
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
#[ignore = "needs PostgreSQL"]
async fn sessions_end_by_the_clock_of_the_database() {
    let world = World::new().await;
    let app = world.instance().await;
    let mut browser = Browser::new(&app);
    assert_eq!(browser.sign_in().await.status(), 303);
    let (idle, end) = world.ends().await;
    assert!(near(idle, 3600.0) && near(end, 8.0 * 3600.0), "{idle} {end}");

    // Not each request writes: only one after a tenth of the time.
    let row = "SELECT xmin::text FROM ironwire_sessions WHERE user_key IS NOT NULL";
    let before = world.text(row).await;
    let shift = "UPDATE ironwire_sessions SET ends_at = ends_at - interval '5 minutes'";
    world.run(shift).await;
    let shifted = world.text(row).await;
    assert_ne!(before, shifted);
    for _ in 0..5 {
        assert_eq!(browser.get("/me").await.status(), 200);
    }
    assert_eq!(world.text(row).await, shifted);
    world.run(shift).await;
    assert_eq!(browser.get("/me").await.status(), 200);
    let written = world.text(row).await;
    assert!(near(world.ends().await.0, 3600.0));
    assert_eq!(browser.get("/me").await.status(), 200);
    assert_eq!(world.text(row).await, written);

    // Use never moves the end at all.
    world.run("UPDATE ironwire_sessions SET expires_at = now() + interval '10 minutes', ends_at = now() + interval '1 minute'").await;
    assert_eq!(browser.get("/me").await.status(), 200);
    let (idle, end) = world.ends().await;
    assert!(near(idle, 600.0) && near(end, 600.0), "{idle} {end}");

    // Too long without use, and too old.
    for sql in [
        "UPDATE ironwire_sessions SET expires_at = now() + interval '1 hour', ends_at = now() - interval '1 second'",
        "UPDATE ironwire_sessions SET expires_at = now() - interval '1 second', ends_at = now() + interval '1 hour'",
    ] {
        world.run(sql).await;
        assert_eq!(browser.get("/me").await.status(), 401, "{sql}");
        assert_eq!(browser.get("/me").await.status(), 401, "{sql}");
    }

    // Without a limit for that.
    let mut config = world.config.clone();
    config.session_idle = None;
    let db = Database::connect(&world.test.config).await.unwrap();
    let app = application_with(config, PostgresStore::new(db)).await;
    world.run("DELETE FROM ironwire_sessions").await;
    let mut browser = Browser::new(&app);
    assert_eq!(browser.sign_in().await.status(), 303);
    let (idle, end) = world.ends().await;
    assert!(idle == end && near(end, 8.0 * 3600.0), "{idle} {end}");
    assert_eq!(browser.get("/me").await.status(), 200);
    world.end().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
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
#[ignore = "needs PostgreSQL"]
async fn the_provider_ends_a_session_everywhere() {
    let world = World::new().await;
    let (first, second) = (world.instance().await, world.instance().await);
    let (mut one, mut other) = (Browser::new(&first), Browser::new(&second));
    for (browser, id) in [(&mut one, "one"), (&mut other, "other")] {
        world.provider.change(|it| it.change_claims = Some(Box::new(move |it| drop(it.insert("sid".into(), id.into())))));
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
#[ignore = "needs PostgreSQL"]
async fn an_older_table_gets_its_new_column() {
    let test = TestDatabase::create().await;
    let db = test.connect().await;
    db.migrate::<Before>().await.unwrap();
    let old = "INSERT INTO ironwire_sessions VALUES ('session:1', 'user:1', 'old', now() + interval '1 hour', now() + interval '1 hour')";
    sqlx::query(old).execute(db.pool()).await.unwrap();
    db.migrate::<Migrator>().await.unwrap();
    db.migrate::<Migrator>().await.unwrap();
    let store = PostgresStore::new(db.clone());
    assert_eq!(store.load("session:1", None).await.unwrap().as_deref(), Some("old"));
    assert_eq!(store.remove_all("user:1").await.unwrap(), 1);
    db.close().await;
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn tokens_are_renewed_once_and_belong_to_one_session() {
    let world = World::new().await;
    world.provider.change(|it| {
        it.token_lifetime = Some(2);
        it.refresh_tokens = Some(Vec::new());
    });
    let instances = [world.instance().await, world.instance().await, world.instance().await];
    let mut browser = Browser::new(&instances[0]);
    browser.sign_in().await;
    tokio::time::sleep(Duration::from_millis(2100)).await;
    world.provider.change(|it| {
        it.token_lifetime = Some(300);
        it.token_delay = Duration::from_millis(200);
    });
    let all: Vec<_> = (0..12)
        .map(|count| {
            let mut copy = Browser { app: instances[count % 3].clone(), cookies: browser.cookies.clone() };
            tokio::spawn(async move { copy.get("/token").await.text().to_string() })
        })
        .collect();
    let mut tokens = Vec::new();
    for one in all {
        tokens.push(one.await.unwrap());
    }
    tokens.dedup();
    assert_eq!((tokens.len(), world.provider.token_calls()), (1, 2));

    // Who can write to the table cannot give the tokens to another session.
    let mut thief = Browser::new(&instances[0]);
    thief.sign_in().await;
    assert_eq!(thief.get("/token").await.status(), 200);
    let sql = "UPDATE ironwire_sessions SET value = jsonb_set(value::jsonb, '{tokens}', (
            SELECT value::jsonb -> 'tokens' FROM ironwire_sessions WHERE user_key IS NOT NULL ORDER BY expires_at LIMIT 1
        ))::text WHERE user_key IS NOT NULL";
    assert_eq!(world.run(sql).await, 2);
    assert_eq!(thief.get("/token").await.status(), 401);
    assert_eq!(thief.get("/me").await.status(), 200);
    assert_eq!(browser.get("/token").await.text(), tokens[0]);
    world.end().await;
}

/// That is no sign-out: the browser keeps its session, and can go on later.
#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn the_database_goes_away() {
    let world = World::new().await;
    let app = world.instance().await;
    let mut browser = Browser::new(&app);
    assert_eq!(browser.sign_in().await.status(), 303);
    let mut late = Browser::new(&app);
    let url = late.login("/login").await;
    let back = late.authorize(&url).await;

    let name = world.test.name.clone();
    let admin = TestDatabase::create().await;
    admin.admin(&format!("ALTER DATABASE {name} ALLOW_CONNECTIONS false")).await;
    let end = format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{name}'");
    admin.admin(&end).await;
    for _ in 0..3 {
        assert_eq!(browser.get("/me").await.status(), 503);
    }
    assert_eq!(late.get(&back).await.status(), 503);
    assert_eq!(log_out(&mut browser).await, 503);
    // Who has no session needs no database.
    assert_eq!(Browser::new(&app).get("/me").await.status(), 401);

    admin.admin(&format!("ALTER DATABASE {name} ALLOW_CONNECTIONS true")).await;
    assert_eq!(browser.get("/me").await.status(), 200);
    assert_eq!(late.get(&back).await.status(), 303);
    assert_eq!(log_out(&mut browser).await, 200);
    assert_eq!(browser.get("/me").await.status(), 401);
    admin.remove().await;
    world.end().await;
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn the_table_and_the_log_let_nobody_in() {
    // It is one for the whole program, so it also has what other tests do.
    static LOG: OnceLock<Log> = OnceLock::new();
    let log = LOG.get_or_init(Log::default);
    let writer = log.clone();
    tracing_subscriber::fmt().with_env_filter("trace").with_ansi(false).with_writer(move || writer.clone()).init();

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
    // One that writes, too.
    world.run("UPDATE ironwire_sessions SET ends_at = now() + interval '1 minute'").await;
    assert_eq!(browser.get("/me").await.status(), 200);
    secrets.extend(world.provider.behaviour.lock().unwrap().secrets.clone());
    let table = world.text("SELECT string_agg(ironwire_sessions::text, ' ') FROM ironwire_sessions").await;
    assert!(table.contains("user-1") && table.contains("login:") && table.contains("session:"), "{table}");
    let hashes: Vec<String> =
        sqlx::query_scalar("SELECT key FROM ironwire_sessions").fetch_all(world.db.pool()).await.unwrap();
    assert_eq!(hashes.len(), 2);

    // What is in the table is no cookie.
    let hash = hashes.iter().find(|it| it.starts_with("session:")).unwrap();
    for forged in [hash.as_str(), &hash["session:".len()..]] {
        let mut thief = Browser::new(&app);
        thief.cookies.insert("__Host-session".to_string(), forged.to_string());
        assert_eq!(thief.get("/me").await.status(), 401);
    }

    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains("INSERT INTO ironwire_sessions"), "the statements are not in the log");
    assert!(secrets.len() > 3);
    for secret in secrets.iter().filter(|it| !it.is_empty()) {
        assert!(!table.contains(secret.as_str()), "{secret:?} is in the table");
        assert!(!log.contains(secret.as_str()), "{secret:?} is in the log");
    }
    for hash in &hashes {
        assert!(!log.contains(hash.split(':').nth(1).unwrap()), "{hash:?} is in the log");
    }
    world.end().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn what_has_ended_is_deleted() {
    let world = World::new().await;
    let fill = "INSERT INTO ironwire_sessions (key, user_key, value, expires_at, ends_at)
        SELECT 'session:' || n, 'user:1', '', now() + n * interval '1 minute', now() + n * interval '1 minute'
        FROM generate_series(-5000, 100) AS n WHERE n <> 0";
    world.run(fill).await;
    // Several at once, and none of them deletes one that has not ended.
    let stores = [0; 4].map(|_| PostgresStore::new(world.db.clone()));
    for (count, store) in stores.iter().enumerate() {
        assert!(store.use_once(format!("login:{count}"), Duration::from_secs(600)).await.unwrap());
    }
    let count = "SELECT count(*)::text FROM ironwire_sessions WHERE ends_at <= now()";
    for _ in 0..100 {
        if world.text(count).await == "0" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(world.text(count).await, "0");
    assert_eq!(world.text("SELECT count(*)::text FROM ironwire_sessions").await, "104");

    // A sign-in is remembered for longer than its cookie is good, since the
    // clocks of two machines are never the same.
    let left = "SELECT extract(epoch FROM ends_at - now())::int::text FROM ironwire_sessions WHERE key = 'login:0'";
    assert!((880..=900).contains(&world.text(left).await.parse::<i32>().unwrap()));
    assert!(!stores[1].use_once("login:0".to_string(), Duration::from_secs(600)).await.unwrap());
    stores[1].remove("login:0").await.unwrap();
    assert!(stores[2].use_once("login:0".to_string(), Duration::from_secs(600)).await.unwrap());

    // Other notes last no longer than they should.
    let short = || stores[0].use_once("renewal:1".to_string(), Duration::from_millis(300));
    assert!(short().await.unwrap());
    assert!(!short().await.unwrap());
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(short().await.unwrap());

    // A session that has ended gets no new value, and one that has not does.
    assert!(stores[0].replace("session:8", "new".to_string()).await.unwrap());
    assert_eq!(stores[1].load("session:8", None).await.unwrap().as_deref(), Some("new"));
    for column in [
        "UPDATE ironwire_sessions SET ends_at = now() WHERE key = 'session:8'",
        "UPDATE ironwire_sessions SET expires_at = now(), ends_at = now() + interval '1 hour' WHERE key = 'session:8'",
    ] {
        world.run(column).await;
        assert!(!stores[0].replace("session:8", "late".to_string()).await.unwrap());
    }
    assert!(!stores[0].replace("session:none", "late".to_string()).await.unwrap());

    // An ID that is there already takes nobody's session over.
    let same = NewSession {
        key: "session:7".to_string(),
        user: "user:2".to_string(),
        provider_session: None,
        value: "other".to_string(),
        lifetime: Duration::from_secs(60),
        idle: None,
    };
    assert!(stores[0].save(same).await.is_err());
    assert_eq!(stores[0].load("session:7", None).await.unwrap().as_deref(), Some(""));
    world.end().await;
}
