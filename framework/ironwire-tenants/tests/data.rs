//! What a customer can do to the rows of another, on a real PostgreSQL.

use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, Statement, TransactionTrait};
use ironwire_data::sea_orm_migration::prelude::*;
use ironwire_data::testing::TestDatabase;
use ironwire_data::{DataConfig, Database, sqlx};
use ironwire_tenants::{TENANT_COLUMN, Tenant, TenantDatabase, protect};

struct Orders;

impl MigrationName for Orders {
    fn name(&self) -> &str {
        "0001_orders"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Orders {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = format!(
            "CREATE TABLE orders (id bigint NOT NULL, item text NOT NULL, {TENANT_COLUMN}, PRIMARY KEY (tenant, id));
            CREATE TABLE parts (id bigint NOT NULL, order_id bigint NOT NULL, {TENANT_COLUMN}, PRIMARY KEY (tenant, id),
                FOREIGN KEY (tenant, order_id) REFERENCES orders (tenant, id));
            CREATE TABLE countries (name text PRIMARY KEY)"
        );
        manager.get_connection().execute_unprepared(&sql).await?;
        protect(manager, "orders").await?;
        protect(manager, "public.parts").await
    }
}

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(Orders)]
    }
}

/// The rule that `protect` makes.
const RULE: &str = "USING (tenant = current_setting('ironwire.tenant', true)) WITH CHECK (tenant = current_setting('ironwire.tenant', true))";
const AGAIN: &str = "DROP POLICY ironwire_tenant ON orders; CREATE POLICY ironwire_tenant ON orders AS RESTRICTIVE
    USING (tenant = current_setting('ironwire.tenant', true)) WITH CHECK (tenant = current_setting('ironwire.tenant', true))";

const SHARED: [&str; 2] = ["public.countries", "public.seaql_migrations"];

fn tenant(name: &str) -> Tenant {
    Tenant::known(name).unwrap()
}

/// The owner of the tables, and the database as the application has it.
async fn start() -> (TestDatabase, Database, TenantDatabase) {
    let test = TestDatabase::create().await;
    let owner = test.connect().await;
    owner.migrate::<Migrator>().await.unwrap();
    let db = TenantDatabase::new(&test.connect_bound().await, &SHARED).await.unwrap();
    (test, owner, db)
}

async fn run(db: &DatabaseTransaction, sql: &str) -> Result<u64, DbErr> {
    db.execute_raw(Statement::from_string(DbBackend::Postgres, sql)).await.map(|it| it.rows_affected())
}

async fn items(db: &DatabaseTransaction) -> Vec<String> {
    let all = Statement::from_string(DbBackend::Postgres, "SELECT tenant || ' ' || item AS it FROM orders ORDER BY 1");
    db.query_all_raw(all).await.unwrap().iter().map(|it| it.try_get("", "it").unwrap()).collect()
}

/// Runs it for this customer, and keeps what it did.
async fn done(db: &TenantDatabase, name: &str, sql: &str) -> Result<u64, DbErr> {
    let transaction = db.begin(&tenant(name)).await.unwrap();
    let count = run(&transaction, sql).await?;
    transaction.commit().await?;
    Ok(count)
}

#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn no_statement_reaches_the_rows_of_another() {
    let (test, owner, db) = start().await;
    // The same key for both, which neither notices.
    for name in ["acme", "Bolt's"] {
        assert_eq!(done(&db, name, "INSERT INTO orders (id, item) VALUES (1, 'cup')").await.unwrap(), 1);
    }
    let of_acme = db.begin(&tenant("acme")).await.unwrap();
    assert_eq!(items(&of_acme).await, ["acme cup"]);
    drop(of_acme);
    // Each names the other, or all.
    for (sql, count) in [
        ("UPDATE orders SET item = 'x' WHERE tenant = 'Bolt''s'", 0),
        ("DELETE FROM orders WHERE tenant = 'Bolt''s'", 0),
        ("UPDATE orders SET item = 'pan'", 1),
        ("DELETE FROM orders", 1),
    ] {
        assert_eq!(done(&db, "acme", sql).await.unwrap(), count, "{sql}");
    }
    for sql in [
        "INSERT INTO orders (id, item, tenant) VALUES (2, 'x', 'Bolt''s')",
        "INSERT INTO orders (id, item, tenant) VALUES (1, 'x', 'Bolt''s') ON CONFLICT (tenant, id) DO UPDATE SET item = 'x'",
        // There is such an order, of the other.
        "INSERT INTO parts (id, order_id) VALUES (1, 1)",
        "INSERT INTO parts (id, order_id, tenant) VALUES (1, 1, 'Bolt''s')",
    ] {
        assert!(done(&db, "acme", sql).await.is_err(), "{sql}");
    }
    done(&db, "acme", "INSERT INTO orders (id, item) VALUES (3, 'mug')").await.unwrap();
    assert!(done(&db, "acme", "UPDATE orders SET tenant = 'Bolt''s'").await.is_err());
    let all: Vec<String> = sqlx::query_scalar("SELECT tenant || ' ' || item FROM orders ORDER BY 1")
        .fetch_all(owner.pool())
        .await
        .unwrap();
    assert_eq!(all, ["Bolt's cup", "acme mug"]);
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn the_customer_ends_with_the_transaction() {
    let (test, _owner, db) = start().await;
    done(&db, "acme", "INSERT INTO orders (id, item) VALUES (1, 'cup')").await.unwrap();
    // One connection, which all get in turn.
    let mut one = db.without_tenant().pool().connect_options().as_ref().clone();
    one = one.application_name("one");
    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect_with(one).await.unwrap();
    let mut transaction = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('ironwire.tenant', 'acme', true)").execute(&mut *transaction).await.unwrap();
    transaction.commit().await.unwrap();
    let count = "SELECT count(*) FROM orders";
    assert_eq!(sqlx::query_scalar::<_, i64>(count).fetch_one(&pool).await.unwrap(), 0);

    for end in ["commit", "rollback", "drop", "error"] {
        // All connections of the pool.
        for _ in 0..8 {
            let transaction = db.begin(&tenant("acme")).await.unwrap();
            assert_eq!(items(&transaction).await.len(), 1);
            match end {
                "commit" => transaction.commit().await.unwrap(),
                "rollback" => transaction.rollback().await.unwrap(),
                "drop" => drop(transaction),
                _ => assert!(run(&transaction, "SELECT 1 / 0").await.is_err()),
            }
            let left: i64 = sqlx::query_scalar(count).fetch_one(db.without_tenant()).await.unwrap();
            assert_eq!(left, 0, "{end}");
            let mut other = db.begin_sqlx(&tenant("other")).await.unwrap();
            let left: i64 = sqlx::query_scalar(count).fetch_one(&mut *other).await.unwrap();
            assert_eq!(left, 0, "{end}");
        }
    }
    // Nobody writes without a customer either.
    let insert = "INSERT INTO orders (id, item) VALUES (9, 'x')";
    assert!(sqlx::query(insert).execute(db.without_tenant()).await.is_err());
    let mut of_acme = db.begin_sqlx(&tenant("acme")).await.unwrap();
    sqlx::query(insert).execute(&mut *of_acme).await.unwrap();
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn a_transaction_has_one_customer() {
    let (test, _owner, db) = start().await;
    let transaction = db.begin(&tenant("acme")).await.unwrap();
    tenant("acme").enter(&transaction).await.unwrap();
    assert_eq!(tenant("other").enter(&transaction).await.unwrap_err().status(), 500);
    run(&transaction, "INSERT INTO orders (id, item) VALUES (1, 'cup')").await.unwrap();
    // Also inside of another one.
    let inner = transaction.begin().await.unwrap();
    assert!(tenant("other").enter(&inner).await.is_err());
    assert_eq!(items(&inner).await, ["acme cup"]);
    inner.rollback().await.unwrap();
    assert_eq!(items(&transaction).await, ["acme cup"]);
    drop(transaction);
    // One that ends takes its customer with it.
    let outer = db.without_tenant().begin().await.unwrap();
    let inner = outer.begin().await.unwrap();
    tenant("acme").enter(&inner).await.unwrap();
    inner.rollback().await.unwrap();
    tenant("other").enter(&outer).await.unwrap();
    assert!(items(&outer).await.is_empty());
    drop(outer);
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn a_connection_that_has_a_customer() {
    let (test, _owner, db) = start().await;
    // Somebody has set one for the whole connection, all four of the pool.
    let mut open = Vec::new();
    for _ in 0..4 {
        let mut it = db.begin_sqlx(&tenant("acme")).await.unwrap();
        sqlx::query("SELECT set_config('ironwire.tenant', 'acme', false)").execute(&mut *it).await.unwrap();
        open.push(it);
    }
    for it in open {
        it.commit().await.unwrap();
    }
    let error = db.begin_sqlx(&tenant("other")).await.map(drop).unwrap_err();
    assert_eq!(error.status(), 500);
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn the_start_finds_what_is_open() {
    let (test, owner, db) = start().await;
    let bound = db.without_tenant();
    let role = format!("{}_bound", test.name);
    let check = async |shared: &[&str]| match TenantDatabase::new(bound, shared).await {
        Ok(_) => String::new(),
        Err(error) => error.to_string(),
    };
    let sql = async |sql: String| owner.orm().execute_unprepared(&sql).await.map(drop).unwrap();
    assert_eq!(check(&SHARED).await, "");
    assert!(check(&SHARED[1..]).await.contains("public.countries:"));

    // What is made, with what is granted, and what undoes it.
    let grant = format!("; GRANT SELECT ON x TO {role}");
    for (make, undo) in [
        (format!("CREATE TABLE x (tenant text){grant}"), "DROP TABLE x"),
        // Its name is enough.
        (format!("CREATE TABLE x (a text, b text); GRANT SELECT (b) ON x TO {role}"), "DROP TABLE x"),
        (format!("CREATE TABLE x (a text); GRANT TRUNCATE ON x TO {role}"), "DROP TABLE x"),
        (format!("CREATE VIEW x AS SELECT * FROM orders{grant}"), "DROP VIEW x"),
        (format!("CREATE MATERIALIZED VIEW x AS SELECT * FROM orders{grant}"), "DROP MATERIALIZED VIEW x"),
        (format!("CREATE TABLE x (a int) PARTITION BY RANGE (a){grant}"), "DROP TABLE x"),
        (
            format!(
                "CREATE SCHEMA more; CREATE TABLE more.x (a int); GRANT USAGE ON SCHEMA more TO {role}; GRANT SELECT ON more.x TO {role}"
            ),
            "DROP SCHEMA more CASCADE",
        ),
        (
            format!(
                "CREATE FOREIGN DATA WRAPPER w; CREATE SERVER s FOREIGN DATA WRAPPER w; CREATE FOREIGN TABLE x (a int) SERVER s{grant}"
            ),
            "DROP FOREIGN DATA WRAPPER w CASCADE",
        ),
        (format!("DROP POLICY ironwire_tenant ON orders; CREATE POLICY ironwire_tenant ON orders {RULE}"), AGAIN),
        (
            format!(
                "DROP POLICY ironwire_tenant ON orders; CREATE POLICY ironwire_tenant ON orders AS RESTRICTIVE FOR UPDATE {RULE}"
            ),
            AGAIN,
        ),
        ("ALTER TABLE orders DISABLE ROW LEVEL SECURITY".into(), "ALTER TABLE orders ENABLE ROW LEVEL SECURITY"),
        ("ALTER TABLE orders NO FORCE ROW LEVEL SECURITY".into(), "ALTER TABLE orders FORCE ROW LEVEL SECURITY"),
        (
            "ALTER POLICY ironwire_tenant ON orders USING (true)".into(),
            "ALTER POLICY ironwire_tenant ON orders USING (tenant = current_setting('ironwire.tenant', true))",
        ),
        (
            "ALTER POLICY ironwire_tenant ON orders WITH CHECK (true)".into(),
            "ALTER POLICY ironwire_tenant ON orders WITH CHECK (tenant = current_setting('ironwire.tenant', true))",
        ),
        (
            "ALTER POLICY ironwire_tenant ON orders TO CURRENT_USER".into(),
            "ALTER POLICY ironwire_tenant ON orders TO PUBLIC",
        ),
        (
            "ALTER POLICY ironwire_tenant ON orders RENAME TO y".into(),
            "ALTER POLICY y ON orders RENAME TO ironwire_tenant",
        ),
    ] {
        sql(make.clone()).await;
        let found = check(&SHARED).await;
        assert!(found.starts_with("each customer could see") && !found.contains("parts"), "{make}: {found}");
        sql(undo.into()).await;
        assert_eq!(check(&SHARED).await, "", "{undo}");
    }

    // A view that asks as who uses it, and what the role cannot reach.
    sql(format!("CREATE VIEW x WITH (security_invoker = true) AS SELECT * FROM orders{grant}; CREATE TABLE y (a int)"))
        .await;
    assert_eq!(check(&SHARED).await, "");
    // A rule that lets all through takes nothing away from the one of `protect`.
    sql("CREATE POLICY more ON orders USING (true) WITH CHECK (true)".into()).await;
    done(&db, "acme", "INSERT INTO orders (id, item) VALUES (1, 'cup')").await.unwrap();
    assert!(items(&db.begin(&tenant("other")).await.unwrap()).await.is_empty());

    sql("ALTER TABLE orders ADD UNIQUE (id); CREATE TABLE z (order_id bigint CONSTRAINT short REFERENCES orders (id), tenant text NOT NULL)".into()).await;
    let transaction = owner.begin().await.unwrap();
    protect(&SchemaManager::new(&transaction), "z").await.unwrap();
    transaction.commit().await.unwrap();
    let found = check(&SHARED).await;
    assert!(found.contains("z (short)") && !found.contains("parts"), "{found}");
    sql("DROP TABLE z".into()).await;

    // By a key of the shared table, or into the protected one.
    let table = |reference: &str| {
        format!("CREATE TABLE z (country text CONSTRAINT short REFERENCES countries {reference}, {TENANT_COLUMN})")
    };
    for (reference, is_good) in [
        ("", true),
        ("ON DELETE RESTRICT ON UPDATE NO ACTION", true),
        ("ON DELETE CASCADE", false),
        ("ON DELETE SET NULL", false),
        ("ON DELETE SET DEFAULT", false),
        ("ON UPDATE CASCADE", false),
    ] {
        sql(table(reference)).await;
        let transaction = owner.begin().await.unwrap();
        protect(&SchemaManager::new(&transaction), "z").await.unwrap();
        transaction.commit().await.unwrap();
        let found = check(&SHARED).await;
        assert!(found.is_empty() == is_good && (is_good || found.contains("z (short)")), "{reference}: {found}");
        sql("DROP TABLE z".into()).await;
    }
    for key in [
        "order_id bigint CONSTRAINT short REFERENCES orders (id)",
        "tenant text, order_id bigint, CONSTRAINT short FOREIGN KEY (tenant, order_id) REFERENCES orders (tenant, id)",
    ] {
        sql(format!("CREATE TABLE z ({key})")).await;
        let found = check(&["public.countries", "public.seaql_migrations", "public.z"]).await;
        assert!(found.contains("z (short)"), "{key}: {found}");
        sql("DROP TABLE z".into()).await;
    }

    // Partitions, which nobody reaches but through their tables.
    sql(format!(
        "CREATE TABLE big (id bigint, {TENANT_COLUMN}, PRIMARY KEY (tenant, id)) PARTITION BY LIST (tenant);
        CREATE TABLE big_rest PARTITION OF big DEFAULT;
        CREATE TABLE small (id bigint, {TENANT_COLUMN}, FOREIGN KEY (tenant, id) REFERENCES big (tenant, id) ON DELETE CASCADE)
            PARTITION BY LIST (tenant);
        CREATE TABLE small_rest PARTITION OF small DEFAULT; GRANT SELECT ON big, small TO {role}"
    ))
    .await;
    let transaction = owner.begin().await.unwrap();
    for table in ["big", "small"] {
        protect(&SchemaManager::new(&transaction), table).await.unwrap();
    }
    transaction.commit().await.unwrap();
    assert_eq!(check(&SHARED).await, "");
    sql("DROP TABLE small, big".into()).await;

    // A column that takes `Acme` for `acme`.
    sql("CREATE COLLATION loose (provider = icu, locale = 'und-u-ks-level2', deterministic = false)".into()).await;
    sql("CREATE TABLE z (tenant text COLLATE loose NOT NULL)".into()).await;
    let transaction = owner.begin().await.unwrap();
    protect(&SchemaManager::new(&transaction), "z").await.unwrap();
    transaction.commit().await.unwrap();
    sql(format!("GRANT SELECT ON z TO {role}")).await;
    assert!(check(&SHARED).await.contains("rows of all in public.z:"));
    sql("DROP TABLE z".into()).await;

    // Whoever goes past the rules.
    let error = TenantDatabase::new(&owner, &SHARED).await.unwrap_err();
    assert!(error.to_string().contains("BYPASSRLS"), "{error}");
    let strong = format!("{role}_strong");
    test.admin(&format!("DROP ROLE IF EXISTS {strong}")).await;
    for (make, undo) in [
        (format!("ALTER ROLE {role} BYPASSRLS"), format!("ALTER ROLE {role} NOBYPASSRLS")),
        (format!("ALTER ROLE {role} SUPERUSER"), format!("ALTER ROLE {role} NOSUPERUSER")),
        (format!("CREATE ROLE {strong} BYPASSRLS; GRANT {strong} TO {role}"), format!("DROP ROLE {strong}")),
    ] {
        sql(make.clone()).await;
        assert!(check(&SHARED).await.contains("BYPASSRLS"), "{make}");
        sql(undo).await;
        assert_eq!(check(&SHARED).await, "");
    }
    // A customer for all, from the outside.
    sql(format!("ALTER ROLE {role} SET ironwire.tenant = 'acme'")).await;
    let options = bound.pool().connect_options();
    let host = options.get_host();
    let port = options.get_port();
    test.admin(&format!("ALTER ROLE {role} PASSWORD 'again'")).await;
    let url = format!("postgres://{role}:again@{host}:{port}/{}", test.name);
    let again = Database::connect(&DataConfig { pool_size: 1, ..DataConfig::new(url) }).await.unwrap();
    let error = TenantDatabase::new(&again, &SHARED).await.unwrap_err();
    assert!(error.to_string().contains("name a customer for all"), "{error}");
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn the_owner_is_bound_too() {
    let (test, owner, db) = start().await;
    let role = format!("{}_bound", test.name);
    owner.orm().execute_unprepared(&format!("ALTER TABLE orders OWNER TO {role}")).await.unwrap();
    done(&db, "acme", "INSERT INTO orders (id, item) VALUES (1, 'cup')").await.unwrap();
    assert!(items(&db.begin(&tenant("other")).await.unwrap()).await.is_empty());
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn names_of_tables() {
    let (test, owner, _db) = start().await;
    let transaction = owner.begin().await.unwrap();
    for bad in ["", "Orders", "a b", "a.b.c", "orders; DROP TABLE orders", "a\"b", ".orders"] {
        let error = protect(&SchemaManager::new(&transaction), bad).await.unwrap_err();
        assert!(error.to_string().contains("is not the name of a table"), "{bad}: {error}");
    }
    drop(transaction);
    test.remove().await;
}
