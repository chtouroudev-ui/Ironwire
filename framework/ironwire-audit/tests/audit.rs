//! The log in a real PostgreSQL, with a role that may only add to it. They need TEST_DATABASE_URL
//! (`scripts/postgres.sh start`), so they only run with `--include-ignored`.

use http_body_util::BodyExt;
use ironwire_audit::{Audit, AuditConfig, AuditTables, Broken, Entry, Filter, Head};
use ironwire_data::sea_orm_migration::prelude::*;
use ironwire_data::sqlx::{self, AssertSqlSafe, Executor};
use ironwire_data::testing::TestDatabase;
use ironwire_data::{DataConfig, Database};
use ironwire_security::AuthUser;
use serde_json::json;
use std::time::Duration;

const KEY: &str = "0123456789abcdef0123456789abcdef";
const LOG_IN: &str = "audit_test_app";

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(AuditTables::new().keep(Duration::from_secs(3600)).for_role(LOG_IN))]
    }
}

fn audit() -> Audit {
    Audit::new(AuditConfig::new(KEY)).unwrap().hide("iban")
}

struct World {
    test: TestDatabase,
    /// Who made the tables.
    owner: Database,
    /// Who the application is.
    app: Database,
}

impl World {
    async fn new() -> World {
        let test = TestDatabase::create().await;
        // Tests that run at the same time make the same one.
        let role = format!(
            "DO $$ BEGIN CREATE ROLE {LOG_IN} LOGIN PASSWORD 'only-for-tests'; EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; END $$"
        );
        test.admin(&role).await;
        let owner = test.connect().await;
        owner.migrate::<Migrator>().await.unwrap();
        let (_, server) = test.config.url.rsplit_once('@').unwrap();
        let url = format!("postgres://{LOG_IN}:only-for-tests@{server}");
        let app = Database::connect(&DataConfig { pool_size: 4, ..DataConfig::new(url) }).await.unwrap();
        World { test, owner, app }
    }

    async fn write(&self, tenant: &str, items: std::ops::Range<i64>) {
        let transaction = self.app.begin().await.unwrap();
        for item in items {
            let entry = Entry::by(&AuthUser::new("https://login", "ada", vec![]), "note.changed").on("note", item);
            let entry = entry.changed(&json!({ "title": "a", "n": 1 }), &json!({ "title": "b", "n": 1 })).unwrap();
            audit().record(&transaction, entry.tenant(tenant)).await.unwrap();
        }
        transaction.commit().await.unwrap();
    }

    async fn check(&self, tenant: &str, known: Option<&Head>) -> Result<(i64, Option<i64>, i64), Broken> {
        let checked = audit().verify(&self.app, tenant, known).await.unwrap()?;
        Ok((checked.first, checked.head.map(|it| it.position), checked.waiting))
    }

    /// As somebody who has all rights in the database, but not the key.
    async fn attack(&self, sql: &str) {
        let sql = format!("SET session_replication_role = replica; {sql}; SET session_replication_role = DEFAULT");
        self.owner.pool().execute(AssertSqlSafe(sql)).await.unwrap();
    }

    async fn end(self) {
        self.app.close().await;
        self.owner.close().await;
        self.test.remove().await;
    }
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn an_entry_belongs_to_its_change() {
    let world = World::new().await;
    let audit = audit();
    let transaction = world.app.begin().await.unwrap();
    audit.record(&transaction, Entry::by_itself("nightly", "note.deleted").on("note", 1)).await.unwrap();
    transaction.rollback().await.unwrap();
    assert!(audit.find(&world.app, &Filter::default()).await.unwrap().is_empty());

    let transaction = world.app.begin().await.unwrap();
    let before = json!({ "title": "tea", "password": "p1", "iban": "x", "n": 1 });
    let after = json!({ "title": "coffee", "password": "p2", "iban": "y", "n": 1 });
    let entry = Entry::by_id("https://login", "ada", "note.changed").on("note", 7).via("mcp").with("why", "\0 é").unwrap();
    audit.record(&transaction, entry.changed(&before, &after).unwrap()).await.unwrap();
    let too_long: Vec<String> = (0..200).map(|_| "x".repeat(2000)).collect();
    let entry = Entry::by_itself("import", "x").with("all", too_long).unwrap();
    assert_eq!(audit.record(&transaction, entry).await.unwrap_err().status().as_u16(), 500);
    transaction.commit().await.unwrap();

    let found = audit.find(&world.app, &Filter::default()).await.unwrap();
    let [it] = &found[..] else { panic!("{found:?}") };
    let who = (&*it.issuer, &*it.actor, &*it.via, &*it.action, &*it.kind, &*it.item);
    assert_eq!(who, ("https://login", "ada", "mcp", "note.changed", "note", "7"));
    let hidden = json!({ "from": "(hidden)", "to": "(hidden)" });
    let changes = json!({ "title": { "from": "tea", "to": "coffee" }, "password": hidden, "iban": hidden, "why": "\0 é" });
    assert_eq!(serde_json::from_str::<serde_json::Value>(&it.changes).unwrap(), changes);
    assert!(it.at.starts_with("20") && it.at.ends_with('Z') && it.at.len() == 27, "{}", it.at);
    world.end().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn the_application_can_only_add() {
    let world = World::new().await;
    world.write("", 0..3).await;
    audit().chain(&world.app).await.unwrap();
    for table in ["audit_log", "audit_chain", "audit_forgotten"] {
        for sql in [format!("DELETE FROM {table}"), format!("UPDATE {table} SET tenant = 'x'"), format!("TRUNCATE {table}")] {
            let error = world.app.pool().execute(AssertSqlSafe(&*sql)).await.expect_err(&sql);
            assert_eq!(error.as_database_error().unwrap().code().unwrap(), "42501", "{sql}: {error}");
        }
    }
    // Nor can it say when.
    let sql = "INSERT INTO audit_log (at, issuer, actor, via, action, kind, item, request, changes)
        VALUES ('2001-01-01', '', '', '', '', '', '', '', '{}') RETURNING at > now() - interval '1 minute'";
    assert!(sqlx::query_scalar::<_, bool>(sql).fetch_one(world.app.pool()).await.unwrap());
    // Nor have a function with more rights take its own table for the log.
    let sql = "CREATE TEMP TABLE audit_chain (tenant text, position bigint, entry bigint, hash bytea);
        CREATE TEMP TABLE audit_waiting (id bigint); SELECT audit_forget();
        INSERT INTO public.audit_log (issuer, actor, via, action, kind, item, request, changes) VALUES ('', '', '', '', '', '', '', '{}')";
    world.app.pool().execute(sql).await.unwrap();
    let waiting = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM public.audit_waiting");
    assert_eq!(waiting.fetch_one(world.owner.pool()).await.unwrap(), 2);

    // The owner of the tables is told, and may, with some effort.
    for sql in ["DELETE FROM audit_log", "UPDATE audit_chain SET position = 9", "TRUNCATE audit_log"] {
        let error = world.owner.pool().execute(sql).await.expect_err(sql);
        assert!(error.to_string().contains("entries are added to it, and never changed"), "{error}");
    }
    world.end().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn what_was_changed_is_found() {
    let world = World::new().await;
    assert_eq!(world.check("", None).await, Ok((1, None, 0)));
    world.write("", 0..1500).await;
    world.write("shop", 0..3).await;
    assert_eq!(world.check("", None).await, Ok((1, None, 1500)));
    audit().chain(&world.app).await.unwrap();
    assert_eq!(world.check("", None).await, Ok((1, Some(1500), 0)));
    assert_eq!(world.check("shop", None).await, Ok((1, Some(3), 0)));
    assert_eq!(world.check("nobody", None).await, Ok((1, None, 0)));
    let head = audit().head(&world.app, "").await.unwrap().unwrap();
    assert_eq!(world.check("", Some(&head)).await, Ok((1, Some(1500), 0)));
    assert_eq!(audit().verify(&world.app, "shop", Some(&head)).await.unwrap_err().status().as_u16(), 500);
    let other = Audit::new(AuditConfig::new("x".repeat(32))).unwrap();
    assert_eq!(other.verify(&world.app, "", None).await.unwrap(), Err(Broken::Changed { position: 1 }));

    let save = "CREATE TABLE a AS TABLE audit_log; CREATE TABLE c AS TABLE audit_chain";
    world.attack(save).await;
    let restore = "DELETE FROM audit_log; DELETE FROM audit_chain; DELETE FROM audit_waiting;
        INSERT INTO audit_log OVERRIDING SYSTEM VALUE SELECT * FROM a; INSERT INTO audit_chain SELECT * FROM c";
    let entry_of = |position: i64| format!("(SELECT entry FROM audit_chain WHERE tenant = '' AND position = {position})");
    for (sql, broken) in [
        (format!("UPDATE audit_log SET actor = 'bob' WHERE id = {}", entry_of(7)), Broken::Changed { position: 7 }),
        (format!("UPDATE audit_log SET at = at - interval '1 second' WHERE id = {}", entry_of(1200)), Broken::Changed { position: 1200 }),
        (format!("DELETE FROM audit_log WHERE id = {}", entry_of(9)), Broken::Missing { position: 9 }),
        ("DELETE FROM audit_chain WHERE tenant = '' AND position = 1".into(), Broken::Missing { position: 1 }),
        // It moves the others up, so that there is no hole.
        ("DELETE FROM audit_chain WHERE tenant = '' AND position = 5;
          UPDATE audit_chain SET position = -position WHERE tenant = '' AND position > 5;
          UPDATE audit_chain SET position = -position - 1 WHERE tenant = '' AND position < 0".into(), Broken::Changed { position: 5 }),
        // Another customer's.
        (format!("UPDATE audit_log SET tenant = 'shop' WHERE id = {}", entry_of(3)), Broken::Changed { position: 3 }),
        ("DELETE FROM audit_log WHERE tenant = '' AND id > 1490; DELETE FROM audit_chain WHERE tenant = '' AND position > 1490".into(),
         Broken::OtherHead { position: 1500 }),
        ("DELETE FROM audit_log WHERE tenant = ''; DELETE FROM audit_chain WHERE tenant = ''".into(), Broken::OtherHead { position: 1500 }),
    ] {
        world.attack(&sql).await;
        assert_eq!(world.check("", Some(&head)).await, Err(broken), "{sql}");
        world.attack(restore).await;
        assert_eq!(world.check("", Some(&head)).await, Ok((1, Some(1500), 0)));
    }
    // Two that change places.
    world.attack("UPDATE audit_chain SET hash = CASE position WHEN 2 THEN (SELECT hash FROM c WHERE tenant = '' AND position = 3)
        ELSE (SELECT hash FROM c WHERE tenant = '' AND position = 2) END WHERE tenant = '' AND position IN (2, 3)").await;
    assert_eq!(world.check("", None).await, Err(Broken::Changed { position: 2 }));
    world.attack(restore).await;
    // The chain of one customer, as that of another.
    world.attack("UPDATE audit_chain SET tenant = 'other' WHERE tenant = 'shop'").await;
    assert_eq!(world.check("other", None).await, Err(Broken::Changed { position: 1 }));
    world.attack(restore).await;
    // Somebody who has the key writes a new chain. Only a head from before shows it.
    world.attack("UPDATE audit_log SET actor = 'bob' WHERE actor = 'ada' AND tenant = '' AND item = '7';
        DELETE FROM audit_chain; INSERT INTO audit_waiting SELECT id FROM audit_log").await;
    audit().chain(&world.app).await.unwrap();
    assert_eq!(world.check("", None).await, Ok((1, Some(1500), 0)));
    assert_eq!(world.check("", Some(&head)).await, Err(Broken::OtherHead { position: 1500 }));
    world.attack(restore).await;
    // One that the application has taken out before it was chained.
    world.write("", 0..1).await;
    world.app.pool().execute("DELETE FROM audit_waiting").await.unwrap();
    assert!(matches!(world.check("", None).await, Err(Broken::Unchained { .. })));
    world.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs PostgreSQL"]
async fn several_instances() {
    let world = World::new().await;
    let running = [(); 3].map(|()| audit().start(world.app.clone()));
    for round in 0..20 {
        let more = [(); 4].map(|()| world.write(if round % 2 == 0 { "" } else { "shop" }, 0..5));
        let [a, b, c, d] = more;
        tokio::join!(a, b, c, d);
    }
    let start = std::time::Instant::now();
    while world.check("", None).await != Ok((1, Some(200), 0)) || world.check("shop", None).await != Ok((1, Some(200), 0)) {
        assert!(start.elapsed() < Duration::from_secs(60), "{:?}", world.check("", None).await);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for it in running {
        it.stop().await;
    }
    world.end().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn the_old_ones_go() {
    let world = World::new().await;
    let forget = async || sqlx::query_scalar::<_, i64>("SELECT audit_forget()").fetch_one(world.app.pool()).await.unwrap();
    world.write("", 0..10).await;
    world.write("shop", 0..2).await;
    audit().chain(&world.app).await.unwrap();
    let whole = export(&world, "", 0).await;
    // Nobody deletes one that is not old, by asking for it.
    assert_eq!(forget().await, 0);
    let ids = "(SELECT entry FROM audit_chain WHERE tenant = '' AND position IN (1, 2, 3, 4, 6))";
    // Its hashes would not be right any more, which does not matter here: only how many go.
    world.attack(&format!("CREATE TABLE t AS SELECT id, at FROM audit_log; UPDATE audit_log SET at = at - interval '2 hours' WHERE id IN {ids}")).await;
    let old = audit().head(&world.app, "").await.unwrap().unwrap();
    // The 6th is as old, and stays until the 5th can go.
    assert_eq!(forget().await, 4);
    assert_eq!(forget().await, 0);
    world.attack("UPDATE audit_log SET at = (SELECT at FROM t WHERE t.id = audit_log.id)").await;
    assert_eq!(world.check("", Some(&old)).await, Ok((5, Some(10), 0)));
    assert_eq!(world.check("shop", None).await, Ok((1, Some(2), 0)));
    // The start of the chain is bound to what is gone.
    world.attack("UPDATE audit_forgotten SET position = 3").await;
    assert_eq!(world.check("", None).await, Err(Broken::Missing { position: 4 }));
    world.attack("UPDATE audit_forgotten SET position = 4").await;

    // All of it, and it goes on where it was.
    world.attack("UPDATE audit_log SET at = at - interval '2 hours'").await;
    assert_eq!(forget().await, 8);
    assert_eq!(world.check("", Some(&old)).await, Ok((11, Some(10), 0)));
    let other: Head = format!(" 10 {}", "ab".repeat(32)).parse().unwrap();
    assert_eq!(world.check("", Some(&other)).await, Err(Broken::OtherHead { position: 10 }));
    world.write("", 0..1).await;
    audit().chain(&world.app).await.unwrap();
    assert_eq!(world.check("", Some(&old)).await, Ok((11, Some(11), 0)));

    // What was exported before is still good, and so is what goes on from there.
    let checked = audit().verify_export(&*whole, None, Some(&old)).unwrap().unwrap();
    assert_eq!((checked.first, checked.head.as_ref()), (1, Some(&old)));
    let rest = export(&world, "", 10).await;
    let checked = audit().verify_export(&*rest, checked.head.as_ref(), None).unwrap().unwrap();
    assert_eq!((checked.first, checked.head.unwrap().position), (11, 11));
    world.end().await;
}

async fn export(world: &World, tenant: &str, after: i64) -> Vec<u8> {
    audit().export(world.app.clone(), tenant, after).collect().await.unwrap().to_bytes().to_vec()
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn found_and_exported() {
    let world = World::new().await;
    world.write("", 0..2005).await;
    world.write("shop", 0..4).await;
    audit().chain(&world.app).await.unwrap();
    let find = async |filter: Filter| audit().find(&world.app, &filter).await.unwrap();
    let some = |it: &str| Some(it.to_string());
    let all = find(Filter { most: Some(9000), ..Filter::default() }).await;
    assert_eq!((all.len(), &*all[0].item), (1000, "2004"));
    let next = find(Filter { before: Some(all[999].id), most: Some(1), ..Filter::default() }).await;
    assert_eq!(next[0].item, "1004");
    for (filter, count) in [
        (Filter { item: some("7"), kind: some("note"), ..Filter::default() }, 1),
        (Filter { item: some("7"), kind: some("other"), ..Filter::default() }, 0),
        (Filter { item: some("7"), action: some("other"), ..Filter::default() }, 0),
        (Filter { actor: some("bob"), ..Filter::default() }, 0),
        (Filter { issuer: some("other"), ..Filter::default() }, 0),
        (Filter { tenant: "shop".into(), actor: some("ada"), ..Filter::default() }, 4),
        (Filter { from: some("2100-01-01T00:00:00Z"), ..Filter::default() }, 0),
        (Filter { to: some("2001-01-01T00:00:00Z"), ..Filter::default() }, 0),
        (Filter { from: some("2001-01-01T00:00:00Z"), to: some("2100-01-01"), ..Filter::default() }, 100),
    ] {
        assert_eq!(find(filter.clone()).await.len(), count, "{filter:?}");
    }

    let whole = export(&world, "", 0).await;
    let text = String::from_utf8(whole.clone()).unwrap();
    let chained: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_chain").fetch_one(world.app.pool()).await.unwrap();
    assert_eq!((text.lines().count(), chained), (2005, 2009));
    let head = audit().head(&world.app, "").await.unwrap();
    assert_eq!(audit().verify_export(&*whole, None, None).unwrap().unwrap().head, head);
    assert!(export(&world, "nobody", 0).await.is_empty());
    assert_eq!(audit().verify_export(&b""[..], None, head.as_ref()).unwrap(), Err(Broken::OtherHead { position: 2005 }));
    let without = |at: usize| text.lines().enumerate().filter(|it| it.0 != at).map(|it| format!("{}\n", it.1)).collect::<String>();
    let check = |text: &str, known| audit().verify_export(text.as_bytes(), None, known).unwrap();
    assert_eq!(check(&without(4), None), Err(Broken::Missing { position: 5 }));
    assert_eq!(check(&without(2004), head.as_ref()), Err(Broken::OtherHead { position: 2005 }));
    assert_eq!(check(&text.replacen("\"ada\"", "\"bob\"", 3), None), Err(Broken::Changed { position: 1 }));
    // An entry that somebody has deleted is a hole in the export too.
    world.attack("DELETE FROM audit_log WHERE id = (SELECT entry FROM audit_chain WHERE tenant = '' AND position = 1500)").await;
    let holed = export(&world, "", 0).await;
    assert_eq!(audit().verify_export(&*holed, None, None).unwrap(), Err(Broken::Missing { position: 1500 }));
    world.end().await;
}

/// While entries come and go, a check sees one moment.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs PostgreSQL"]
async fn checked_while_it_changes() {
    let world = World::new().await;
    let change = async {
        for _ in 0..60 {
            world.write("", 0..20).await;
            // As if they had been there for long, before they are chained.
            world.attack("UPDATE audit_log SET at = at - interval '2 hours' WHERE at > now() - interval '1 hour'").await;
            audit().chain(&world.app).await.unwrap();
            sqlx::query("SELECT audit_forget()").execute(world.app.pool()).await.unwrap();
        }
    };
    let check = async {
        loop {
            if let Err(broken) = world.check("", None).await {
                panic!("{broken}");
            }
        }
    };
    tokio::select! { () = change => {} () = check => {} }
    world.end().await;
}

#[test]
fn a_key_that_is_too_short() {
    assert!(Audit::new(AuditConfig::new("short")).is_err());
    assert!(AuditConfig::from_variables(|_| None).unwrap_err().to_string().contains("AUDIT_KEY"));
    assert!(!format!("{:?}{:?}", AuditConfig::new(KEY), audit()).contains(KEY));
}
