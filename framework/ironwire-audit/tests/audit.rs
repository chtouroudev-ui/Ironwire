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
const HOUR: Duration = Duration::from_secs(3600);
const LOG_IN: &str = "audit_test_app";

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(AuditTables::new().keep(HOUR).for_role(LOG_IN))]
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

    /// How many rows of the log and of the chain the database has read so far.
    async fn rows_read(&self) -> i64 {
        // Each connection says it a little later.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let sql = "SELECT sum(seq_tup_read + coalesce(idx_tup_fetch, 0))::bigint FROM pg_stat_user_tables WHERE relname LIKE 'audit%'";
        sqlx::query_scalar(sql).fetch_one(self.owner.pool()).await.unwrap()
    }

    async fn check(&self, tenant: &str, known: Option<&Head>) -> Result<(i64, Option<i64>, i64), Broken> {
        let checked = audit().verify(&self.app, tenant, known).await.unwrap()?;
        Ok((checked.first, checked.head.map(|it| it.position), checked.waiting))
    }

    /// Entries that were written and chained two hours ago.
    async fn write_old(&self, tenant: &str, items: std::ops::Range<i64>) {
        self.write(tenant, items).await;
        self.attack("UPDATE audit_log SET at = at - interval '2 hours' WHERE id IN (SELECT id FROM audit_waiting)").await;
        audit().clock_behind(2 * HOUR).chain(&self.app).await.unwrap();
    }

    /// Lets go what is older than an hour, as `start` does.
    async fn forget(&self) {
        let running = audit().keep(HOUR).start(self.app.clone());
        tokio::time::sleep(Duration::from_millis(300)).await;
        running.stop().await;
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
    for (table, column) in [("audit_log", "at"), ("audit_chain", "hash"), ("audit_waiting", "id"), ("audit_forgotten", "mac")] {
        for sql in [format!("DELETE FROM {table}"), format!("UPDATE {table} SET {column} = NULL"), format!("TRUNCATE {table}")] {
            let error = world.app.pool().execute(AssertSqlSafe(&*sql)).await.expect_err(&sql);
            assert_eq!(error.as_database_error().unwrap().code().unwrap(), "42501", "{sql}: {error}");
        }
    }
    // Nor can it say when, or with which number.
    let columns = "issuer, actor, via, action, kind, item, request, changes) VALUES ('', '', '', '', '', '', '', '{}'";
    let hash = "decode(repeat('00', 32), 'hex')";
    for sql in [
        format!("INSERT INTO audit_log (at, {})", columns.replace("VALUES (", "VALUES (now(), ")),
        format!("INSERT INTO audit_log (id, {})", columns.replace("VALUES (", "OVERRIDING SYSTEM VALUE VALUES (-7, ")),
        "INSERT INTO audit_waiting VALUES (1)".into(),
        format!("INSERT INTO audit_chain VALUES ('', 9223372036854775807, -1, now(), {hash})"),
        format!("INSERT INTO audit_forgotten VALUES ('', 1, {hash}, now(), {hash})"),
    ] {
        let error = world.app.pool().execute(AssertSqlSafe(&*sql)).await.expect_err(&sql);
        assert_eq!(error.as_database_error().unwrap().code().unwrap(), "42501", "{sql}: {error}");
    }
    // Nor have a function with more rights take its own table for the log.
    let sql = format!("CREATE TEMP TABLE audit_chain (tenant text, position bigint, entry bigint, chained timestamptz, hash bytea);
        CREATE TEMP TABLE audit_waiting (id bigint); SELECT audit_forget('', 3, now(), {hash});");
    let error = world.app.pool().execute(AssertSqlSafe(&*sql)).await.unwrap_err();
    assert!(error.to_string().contains("younger than 3600 seconds"), "{error}");
    let sql = format!("CREATE TEMP TABLE audit_waiting (id bigint); INSERT INTO public.audit_log ({columns}), ({})", &columns[columns.find("'").unwrap()..]);
    world.app.pool().execute(AssertSqlSafe(sql)).await.unwrap();
    let waiting: Vec<i64> = sqlx::query_scalar("SELECT id FROM public.audit_waiting ORDER BY id").fetch_all(world.owner.pool()).await.unwrap();
    let [first, second] = waiting[..] else { panic!("{waiting:?}") };

    // Only the next places, for entries that wait, each in the chain of its tenant.
    let link = async |tenants: &str, positions: &str, entries: &str| {
        let sql = format!("SELECT public.audit_link('{tenants}', '{positions}', '{entries}', ARRAY[now(), now()], ARRAY[{hash}, {hash}])");
        world.app.pool().execute(AssertSqlSafe(sql)).await.map_err(|it| it.to_string())
    };
    let both = format!("{{{first},{second}}}");
    for positions in ["{4,6}", "{5,6}", "{3,4}", "{4,4}", "{9223372036854775806,9223372036854775807}", "{-1,0}"] {
        let error = link("{\"\",\"\"}", positions, &both).await.unwrap_err();
        assert!(error.contains("not the next places of a chain"), "{positions}: {error}");
    }
    let doubled = format!("{{{first},{first}}}");
    for (tenants, positions, entries) in [
        ("{\"\",\"shop\"}", "{4,1}", &both),
        ("{\"\",\"\"}", "{4,5}", &format!("{{1,{first}}}")),
        ("{\"\",\"\"}", "{4,5}", &doubled),
    ] {
        assert!(link(tenants, positions, entries).await.is_err(), "{tenants} {entries}");
    }
    // The hashes are for `verify` to see.
    link("{\"\",\"\"}", "{4,5}", &both).await.unwrap();
    assert_eq!(world.check("", None).await, Err(Broken::Changed { position: 4 }));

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
    let restore = "DELETE FROM audit_log; DELETE FROM audit_chain; DELETE FROM audit_waiting; DELETE FROM audit_forgotten;
        INSERT INTO audit_log OVERRIDING SYSTEM VALUE SELECT * FROM a; INSERT INTO audit_chain SELECT * FROM c";
    let entry_of = |position: i64| format!("(SELECT entry FROM audit_chain WHERE tenant = '' AND position = {position})");
    for (sql, broken) in [
        (format!("UPDATE audit_log SET actor = 'bob' WHERE id = {}", entry_of(7)), Broken::Changed { position: 7 }),
        (format!("UPDATE audit_log SET at = at - interval '1 second' WHERE id = {}", entry_of(1200)), Broken::Changed { position: 1200 }),
        (format!("DELETE FROM audit_log WHERE id = {}", entry_of(9)), Broken::Missing { position: 9 }),
        ("DELETE FROM audit_chain WHERE tenant = '' AND position = 1".into(), Broken::Missing { position: 1 }),
        // It moves the others up, so that there is no hole.
        ("DELETE FROM audit_chain WHERE tenant = '' AND position = 5;
          UPDATE audit_chain SET position = position + 10000 WHERE tenant = '' AND position > 5;
          UPDATE audit_chain SET position = position - 10001 WHERE tenant = '' AND position > 10000".into(), Broken::Changed { position: 5 }),
        // The same letters, but before Christ, for whom nothing is old enough. And no time at all.
        (format!("UPDATE audit_log SET at = (to_char(at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.US') || '+00 BC')::timestamptz WHERE id = {}", entry_of(8)),
         Broken::Changed { position: 8 }),
        (format!("UPDATE audit_log SET at = 'infinity' WHERE id = {}", entry_of(8)), Broken::Changed { position: 8 }),
        ("UPDATE audit_chain SET chained = chained + interval '1 microsecond' WHERE tenant = '' AND position = 8".into(), Broken::Changed { position: 8 }),
        // The beginning, as if it had been too old. All that this needs but the key is in the tables.
        ("INSERT INTO audit_forgotten SELECT tenant, position, hash, now(), hash FROM audit_chain WHERE tenant = '' AND position = 7;
          DELETE FROM audit_log WHERE id IN (SELECT entry FROM audit_chain WHERE tenant = '' AND position <= 7);
          DELETE FROM audit_chain WHERE tenant = '' AND position <= 7".into(), Broken::Beginning { position: 7 }),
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
    // One that somebody has taken out before it was chained.
    world.write("", 0..1).await;
    world.attack("DELETE FROM audit_waiting").await;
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
    world.write_old("", 0..4).await;
    world.write_old("shop", 0..2).await;
    let known = audit().head(&world.app, "").await.unwrap().unwrap();
    world.write("", 4..10).await;
    audit().chain(&world.app).await.unwrap();
    let old = audit().head(&world.app, "").await.unwrap().unwrap();
    let whole = export(&world, "", 0).await;
    let early = audit().verify(&world.app, "", Some(&known)).await.unwrap().unwrap();
    assert_eq!((early.first, early.late, early.known_is_deleted), (1, 0, false));
    // Without `Audit::keep` all stay.
    audit().start(world.app.clone()).stop().await;
    assert_eq!(world.check("", Some(&old)).await, Ok((1, Some(10), 0)));
    // Somebody who changes times to have entries deleted does not get that far.
    world.attack("CREATE TABLE a AS TABLE audit_log; CREATE TABLE c AS TABLE audit_chain;
        UPDATE audit_log SET at = at - interval '2 hours' WHERE item = '4' AND tenant = '';
        UPDATE audit_chain SET chained = chained - interval '2 hours' WHERE position = 5").await;
    world.forget().await;
    assert_eq!(world.check("", Some(&old)).await, Err(Broken::Changed { position: 5 }));
    world.attack("DELETE FROM audit_log; DELETE FROM audit_chain;
        INSERT INTO audit_log OVERRIDING SYSTEM VALUE SELECT * FROM a; INSERT INTO audit_chain SELECT * FROM c").await;

    world.forget().await;
    assert_eq!(world.check("", Some(&old)).await, Ok((5, Some(10), 0)));
    assert_eq!(world.check("shop", None).await, Ok((3, Some(2), 0)));
    // The very end of what is gone can be compared, and nothing before it.
    assert!(!audit().verify(&world.app, "", Some(&known)).await.unwrap().unwrap().known_is_deleted);
    let earlier: Head = format!(" 3 {}", "ab".repeat(32)).parse().unwrap();
    let checked = audit().verify(&world.app, "", Some(&earlier)).await.unwrap().unwrap();
    assert!(checked.known_is_deleted, "{checked:?}");
    // The start of the chain is bound to what is gone, and to its tenant.
    for change in ["position = 3", "hash = mac", "at = at + interval '1 second'", "mac = hash"] {
        world.attack(&format!("CREATE TABLE f AS TABLE audit_forgotten; UPDATE audit_forgotten SET {change} WHERE tenant = ''")).await;
        assert!(matches!(world.check("", None).await, Err(Broken::Beginning { .. })), "{change}");
        world.attack("DELETE FROM audit_forgotten; INSERT INTO audit_forgotten SELECT * FROM f; DROP TABLE f").await;
    }
    assert_eq!(world.check("", Some(&old)).await, Ok((5, Some(10), 0)));

    // A chain of which nothing is left goes on where it was.
    world.write("shop", 0..1).await;
    audit().chain(&world.app).await.unwrap();
    assert_eq!(world.check("shop", None).await, Ok((3, Some(3), 0)));

    // What was exported before is still good, and so is what goes on from there.
    let checked = audit().verify_export(&*whole, None, Some(&old)).unwrap().unwrap();
    assert_eq!((checked.first, checked.head.as_ref()), (1, Some(&old)));
    let rest = export(&world, "", 4).await;
    let checked = audit().verify_export(&*rest, Some(&known), Some(&old)).unwrap().unwrap();
    assert_eq!((checked.first, checked.head.unwrap().position), (5, 10));
    world.end().await;
}

/// More than go with one transaction.
#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn many_old_ones_go() {
    let world = World::new().await;
    let sql = "INSERT INTO audit_log (issuer, actor, via, action, kind, item, request, changes)
        SELECT '', '', '', '', '', n, '', '{}' FROM generate_series(1, 12000) n";
    world.app.pool().execute(sql).await.unwrap();
    world.write_old("", 0..1).await;
    assert_eq!(world.check("", None).await, Ok((1, Some(12001), 0)));
    let running = audit().keep(HOUR).start(world.app.clone());
    let start = std::time::Instant::now();
    while world.check("", None).await != Ok((12002, Some(12001), 0)) {
        assert!(start.elapsed() < Duration::from_secs(60), "{:?}", world.check("", None).await);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    running.stop().await;
    world.end().await;
}

/// Entries that somebody has put into the tables are in the chain, and it says when they came there.
#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn an_old_entry_that_is_new() {
    let world = World::new().await;
    world.write("", 0..5).await;
    // A change that was not committed leaves a number free.
    let transaction = world.app.begin().await.unwrap();
    audit().record(&transaction, Entry::by_itself("x", "x")).await.unwrap();
    transaction.rollback().await.unwrap();
    world.write("", 5..10).await;
    audit().chain(&world.app).await.unwrap();
    world.attack("INSERT INTO audit_log (id, at, issuer, actor, via, action, kind, item, request, changes) OVERRIDING SYSTEM VALUE
        VALUES (6, '2025-01-01', '', 'bob', 'http', 'note.deleted', 'note', 'forged', '', '{}'); INSERT INTO audit_waiting VALUES (6)").await;
    audit().chain(&world.app).await.unwrap();
    let checked = audit().verify(&world.app, "", None).await.unwrap().unwrap();
    assert_eq!((checked.head.unwrap().position, checked.late), (11, 1));
    let found = audit().find(&world.app, &Filter { item: Some("forged".into()), ..Filter::default() }).await.unwrap();
    assert_eq!((found[0].position, &found[0].at[..4]), (Some(11), "2025"));
    assert!(found[0].chained.as_ref().unwrap() > &"2026".to_string(), "{found:?}");
    // It does not go as an old one either: it has not been there for long.
    world.write("shop", 0..1).await;
    world.attack("UPDATE audit_log SET at = '2025-01-01' WHERE tenant = 'shop'").await;
    audit().chain(&world.app).await.unwrap();
    world.forget().await;
    assert_eq!(world.check("shop", None).await, Ok((1, Some(1), 0)));
    assert_eq!(world.check("", None).await, Ok((1, Some(11), 0)));
    world.end().await;
}

/// Somebody with all rights spoils the chain of one tenant. Those of the others go on.
#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn one_chain_does_not_stop_the_others() {
    let world = World::new().await;
    let spoil = [
        // An index has no order between these, so each is alone at the end of its chain.
        "ALTER TABLE audit_chain DROP CONSTRAINT audit_chain_hash_check; UPDATE audit_chain SET hash = '\\x00' WHERE tenant = 'a'",
        "UPDATE audit_chain SET position = 9223372036854775807 WHERE tenant = 'b'",
        "INSERT INTO audit_forgotten SELECT tenant, position, hash, now(), hash FROM audit_chain WHERE tenant = 'c'; DELETE FROM audit_chain WHERE tenant = 'c'",
        // One that is chained, and waits all the same.
        "INSERT INTO audit_waiting SELECT entry FROM audit_chain WHERE tenant = 'd'",
    ];
    for tenant in ["a", "b", "c", "d", "shop"] {
        world.write(tenant, 0..1).await;
    }
    audit().chain(&world.app).await.unwrap();
    for sql in spoil {
        world.attack(sql).await;
    }
    for tenant in ["a", "b", "c", "d", "shop"] {
        // More than one batch, so that those that cannot go on are before the others.
        world.write(tenant, 1..700).await;
    }
    let error = audit().chain(&world.app).await.unwrap_err().to_string();
    assert!(error.contains("of 3 tenants cannot go on, the first is \"a\""), "{error}");
    assert_eq!(world.check("shop", None).await, Ok((1, Some(700), 0)));
    assert_eq!(world.check("d", None).await, Ok((1, Some(700), 1)));
    // Nor does it end what runs.
    let running = audit().keep(HOUR).start(world.app.clone());
    world.write("shop", 0..1).await;
    let start = std::time::Instant::now();
    while world.check("shop", None).await != Ok((1, Some(701), 0)) {
        assert!(start.elapsed() < Duration::from_secs(60), "{:?}", world.check("shop", None).await);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    running.stop().await;
    world.end().await;
}

fn memory(what: &str) -> usize {
    let text = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = text.lines().find(|it| it.starts_with(what)).unwrap();
    line.split_whitespace().nth(1).unwrap().parse::<usize>().unwrap() / 1024
}

/// Long entries are read a few at a time. Alone in its process: the others need memory too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs PostgreSQL"]
async fn long_entries() {
    if std::env::var_os("ALONE").is_none() {
        let itself = std::env::current_exe().unwrap();
        let args = ["long_entries", "--exact", "--include-ignored", "--nocapture"];
        let status = std::process::Command::new(itself).args(args).env("ALONE", "1").status().unwrap();
        assert!(status.success());
        return;
    }
    let world = World::new().await;
    // 400 entries of 200 KB.
    let sql = "INSERT INTO audit_log (issuer, actor, via, action, kind, item, request, changes)
        SELECT '', '', '', '', '', n, '', jsonb_build_object('a', repeat('x', 200000)) FROM generate_series(1, 400) n";
    world.app.pool().execute(sql).await.unwrap();
    let before = memory("VmRSS");
    audit().chain(&world.app).await.unwrap();
    assert_eq!(world.check("", None).await, Ok((1, Some(400), 0)));
    let one = audit();
    let all: Vec<_> = (0..4).map(|_| one.export(world.app.clone(), "", 0).unwrap()).collect();
    // The fifth has to wait, and comes once one of them is gone.
    let error = one.export(world.app.clone(), "", 0).unwrap_err();
    assert_eq!((error.status().as_u16(), all.len()), (503, 4));
    tokio::time::sleep(Duration::from_secs(1)).await;
    let found = one.find(&world.app, &Filter { most: Some(1000), ..Filter::default() }).await.unwrap();
    assert!((15..25).contains(&found.len()), "{}", found.len());
    let more = memory("VmHWM") - before;
    assert!(more < 60, "{more} MiB");
    let mut all = all.into_iter();
    let whole = all.next().unwrap().collect().await.unwrap().to_bytes();
    assert_eq!(audit().verify_export(&*whole, None, None).unwrap().unwrap().head.unwrap().position, 400);
    drop(all);
    let start = std::time::Instant::now();
    while one.export(world.app.clone(), "", 0).is_err() {
        assert!(start.elapsed() < Duration::from_secs(10));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    world.end().await;
}

/// What a client can choose is its own mistake.
#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn odd_texts_and_times() {
    let world = World::new().await;
    // No two letters of it can be packed, as those of a text that is repeated.
    let letters = |count: u64| (0..count).map(|it| char::from(33 + (it.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) as u8 % 90)).collect::<String>();
    let long = letters(512);
    let transaction = world.app.begin().await.unwrap();
    let entry = Entry::by_id(&long, &long, &long).on(&long, &long).tenant(&long).via(&long);
    audit().record(&transaction, entry).await.unwrap();
    let error = audit().record(&transaction, Entry::by_itself("x", "x").on("note", letters(513))).await.unwrap_err();
    assert_eq!(error.status().as_u16(), 422);
    // Which does not undo the change that is there already.
    transaction.commit().await.unwrap();
    // Nor does the database take it from somebody who does not ask `record`.
    for columns in ["'', '', '', '', '', repeat('x', 513), '', '{}'", "'', '', '', '', '', '', '', repeat('x', 262145)"] {
        let sql = format!("INSERT INTO audit_log (issuer, actor, via, action, kind, item, request, changes) VALUES ({columns})");
        assert!(world.app.pool().execute(AssertSqlSafe(sql)).await.unwrap_err().to_string().contains("audit_log_is_short"));
    }
    for (time, status) in [("nonsense", 400), ("", 400), ("2026-13-01", 400), ("2026-12-01 00:00 Moon/Base", 400), ("\0", 422)] {
        for filter in [
            Filter { from: Some(time.into()), ..Filter::default() },
            Filter { to: Some(time.into()), ..Filter::default() },
        ] {
            let error = audit().find(&world.app, &filter).await.unwrap_err();
            assert_eq!(error.status().as_u16(), status, "{time:?}: {error:?}");
        }
    }
    assert!(audit().find(&world.app, &Filter { from: Some("infinity".into()), ..Filter::default() }).await.unwrap().is_empty());
    world.end().await;
}

async fn export(world: &World, tenant: &str, after: i64) -> Vec<u8> {
    audit().export(world.app.clone(), tenant, after).unwrap().collect().await.unwrap().to_bytes().to_vec()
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
            world.write_old("", 0..20).await;
            audit().keep(HOUR).start(world.app.clone()).stop().await;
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

/// The database believes that the tables are small, as after a fast growth, or knows nothing of them yet.
#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn it_does_not_read_all_for_each_batch() {
    reads_little(true).await;
    reads_little(false).await;
}

async fn reads_little(was_counted: bool) {
    const MANY: i64 = 40_000;
    let world = World::new().await;
    for table in ["audit_log", "audit_waiting", "audit_chain"] {
        let sql = format!("ALTER TABLE {table} SET (autovacuum_enabled = false)");
        world.owner.pool().execute(AssertSqlSafe(sql)).await.unwrap();
    }
    world.write("", 0..100).await;
    audit().chain(&world.app).await.unwrap();
    if was_counted {
        world.owner.pool().execute("ANALYZE audit_log, audit_waiting, audit_chain").await.unwrap();
    }
    let sql = "INSERT INTO audit_log (issuer, actor, via, action, kind, item, request, changes)
        SELECT 'https://login', 'ada', 'http', 'note.changed', 'note', it::text, '', '{}' FROM generate_series(1, $1) AS it";
    sqlx::query(sql).bind(MANY).execute(world.app.pool()).await.unwrap();

    let before = world.rows_read().await;
    audit().chain(&world.app).await.unwrap();
    let chained = world.rows_read().await;
    assert_eq!(world.check("", None).await, Ok((1, Some(MANY + 100), 0)));
    let verified = world.rows_read().await;
    let (chain, verify) = ((chained - before) / MANY, (verified - chained) / MANY);
    assert!(chain <= 15 && verify <= 15, "rows for each entry: {chain} to chain it, {verify} to verify it");
    world.end().await;
}
