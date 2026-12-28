//! What a customer gets of another through each module, and how a request can lie about whose it is.

use ironwire_audit::{Audit, AuditConfig, AuditTables, Entry};
use ironwire_cache::Cache;
use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, Statement};
use ironwire_data::sea_orm_migration::prelude::*;
use ironwire_data::testing::TestDatabase;
use ironwire_data::{DataError, Database, sqlx};
use ironwire_files::{DiskConfig, Files, FilesConfig, Saved, Upload, Uploads};
use ironwire_idempotency::{Idempotency, IdempotencyTable, Once, Turn};
use ironwire_limits::{Rate, RateLimit};
use ironwire_messaging::testing::TestNats;
use ironwire_messaging::{Event, EventTables, Handler, Messaging, MessagingConfig};
use ironwire_redis::SharedCache;
use ironwire_redis::testing::TestRedis;
use ironwire_security::testing::TestIssuer;
use ironwire_security::{Auth, AuthUser};
use ironwire_sse::{EventStream, Feed, FeedConfig};
use ironwire_tenants::{TENANT_COLUMN, Tenant, TenantDatabase, Tenants, protect};
use ironwire_test::{TestClient, TestResponse};
use ironwire_web::{AppError, FromRef, Json, Path, Response, Router, State, StatusCode, get, post};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PATIENCE: Duration = Duration::from_secs(60);

fn tenant(name: &str) -> Tenant {
    Tenant::known(name).unwrap()
}

/// `ada` of this customer.
fn bearer(issuer: &TestIssuer, org: Value) -> String {
    format!("Bearer {}", issuer.token(json!({ "sub": "ada", "org_id": org })))
}

async fn ask(client: &TestClient, path: &str, bearer: &str) -> TestResponse {
    client.get(path).header("Authorization", bearer).send().await
}

#[tokio::test]
async fn only_who_is_signed_in_says_which_customer() {
    let issuer = TestIssuer::start().await;
    let tenants = Tenants::by_claim(&issuer.auth(), "org_id");
    let show = async |tenant: Tenant| tenant.name().to_string();
    let of =
        async |request: ironwire_web::Request| Tenant::of(&request).map_or("none".into(), |it| it.name().to_string());
    let app = Router::new().route("/of", get(of)).route_layer(tenants.require()).route("/show/:id", get(show));
    let client = TestClient::new(app.route("/open", get(of)).with_state(tenants));

    for (claim, name) in [(json!("acme"), "acme"), (json!("Acme GmbH"), "Acme GmbH"), (json!(7), "7")] {
        let bearer = bearer(&issuer, claim);
        for path in ["/of", "/show/1"] {
            // All that a client could try.
            let path = format!("{path}?tenant=other&org_id=other");
            let request = client.get(&path).header("Authorization", &bearer).header("Host", "other.example.org");
            let request = request.header("X-Tenant", "other").header("X-Tenant-Id", "other").header("org_id", "other");
            let answer = request.header("Cookie", "tenant=other").send().await;
            assert_eq!((answer.status().as_u16(), answer.text()), (200, name));
        }
    }
    for path in ["/of", "/show/other"] {
        for bad in [
            json!(null),
            json!(""),
            json!(["acme"]),
            json!({ "a": "acme" }),
            json!(true),
            json!(-1),
            json!("a\nb"),
            json!("x".repeat(81)),
        ] {
            assert_eq!(ask(&client, path, &bearer(&issuer, bad.clone())).await.status(), 403, "{bad}");
        }
        assert_eq!(client.get(path).header("X-Tenant", "acme").send().await.status(), 401);
        assert_eq!(ask(&client, path, "Bearer x").await.status(), 401);
        // Signed by nobody that the application knows.
        let stranger = TestIssuer::start().await;
        assert_eq!(ask(&client, path, &bearer(&stranger, json!("acme"))).await.status(), 401);
    }
    // Where no middleware asks, there is none.
    assert_eq!(ask(&client, "/open", &bearer(&issuer, json!("acme"))).await.text(), "none");
}

#[tokio::test]
async fn by_what_the_application_knows() {
    let (one, two) = (TestIssuer::start().await, TestIssuer::start().await);
    // Each says `acme`, and means another.
    let first = one.config().issuer;
    let find = move |user: &AuthUser| {
        let org: String = user.claim("org_id")?;
        Some(if user.issuer() == first { org } else { format!("partner {org}") })
    };
    for (issuer, name) in [(&one, "acme"), (&two, "partner acme")] {
        let tenants = Tenants::by(&issuer.auth(), find.clone());
        let app = Router::new().route("/", get(async |tenant: Tenant| tenant.name().to_string())).with_state(tenants);
        assert_eq!(ask(&TestClient::new(app), "/", &bearer(issuer, json!("acme"))).await.text(), name);
    }
}

#[tokio::test]
async fn limits_and_caches() {
    let issuer = TestIssuer::start().await;
    let tenants = Tenants::by_claim(&issuer.auth(), "org_id");
    let limit = RateLimit::new("customers", Rate::per_hour(3)).by(|it| Tenant::of(it).map(|it| it.key("")));
    let cache: Cache<(Tenant, u64), String> = Cache::new(100, Duration::from_secs(60));
    let show = move |tenant: Tenant, Path(id): Path<u64>| {
        let cache = cache.clone();
        async move {
            cache.get_or_load((tenant.clone(), id), || async move { Ok(format!("{id} of {}", tenant.name())) }).await
        }
    };
    let app = Router::new().route("/orders/:id", get(show)).route_layer(limit).route_layer(tenants.require());
    let client = TestClient::new(app.with_state(tenants));
    let [acme, bolt] = ["acme", "bolt"].map(|it| bearer(&issuer, json!(it)));
    // All of a customer share what it has, and take nothing from another.
    for _ in 0..3 {
        assert_eq!(ask(&client, "/orders/1", &acme).await.text(), "1 of acme");
    }
    assert_eq!(ask(&client, "/orders/1", &acme).await.status(), 429);
    assert_eq!(ask(&client, "/orders/1", &bolt).await.text(), "1 of bolt");
}

#[tokio::test]
#[ignore = "needs TEST_REDIS_URL"]
async fn values_in_redis() {
    let test = TestRedis::create().await;
    let redis = test.connect().await;
    let cache: SharedCache<String> = SharedCache::new(&redis, "orders", Duration::from_secs(60));
    // `a` with `b:1`, and `a:b` with `1`.
    let names = [("a", "b:1"), ("a:b", "1"), ("A", "b:1"), ("a_3ab", "1")];
    for (name, id) in names {
        let value = async || Ok(format!("{id} of {name}"));
        assert_eq!(cache.get_or_load(tenant(name).key(id), value).await.unwrap(), format!("{id} of {name}"));
    }
    // A customer whose name is that of a module, with an ID that it has chosen.
    let sly = redis.key(tenant("cache").key(format!("6:orders:{}", tenant("a").key("b:1"))));
    let sly: Option<String> = redis
        .run(async move |mut it| ironwire_redis::redis::cmd("GET").arg(sly).query_async(&mut it).await)
        .await
        .unwrap();
    assert_eq!(sly, None);
    cache.remove(tenant("a").key("b:1")).await.unwrap();
    for (name, id) in &names[1..] {
        let kept = cache.get_or_load(tenant(name).key(id), async || Ok("lost".into())).await.unwrap();
        assert_eq!(kept, format!("{id} of {name}"));
    }
    test.remove().await;
}

#[derive(Clone)]
struct Album {
    files: Files,
    tenants: Tenants,
}

impl FromRef<Album> for Tenants {
    fn from_ref(album: &Album) -> Tenants {
        album.tenants.clone()
    }
}

impl FromRef<Album> for Uploads {
    fn from_ref(_: &Album) -> Uploads {
        Uploads::of_any_kind()
    }
}

fn folder(files: &Files, tenant: &Tenant) -> Files {
    files.folder("tenants").folder(&tenant.folder())
}

async fn save(tenant: Tenant, State(album): State<Album>, mut form: Upload) -> Result<Json<Saved>, AppError> {
    let part = form.next().await?.ok_or_else(AppError::not_found)?;
    Ok(Json(folder(&album.files, &tenant).save(part).await?))
}

/// Believes the client about the file, which a real one must not.
async fn open(tenant: Tenant, State(album): State<Album>, Json(file): Json<Saved>) -> Result<Response, AppError> {
    folder(&album.files, &tenant).open(&file).await
}

#[tokio::test]
async fn files() {
    let issuer = TestIssuer::start().await;
    let dir = std::env::temp_dir().join(format!("ironwire-tenants-{}", std::process::id()));
    let files = Files::new(FilesConfig::Disk(DiskConfig::new(&dir, "k".repeat(32)))).unwrap();
    let app = Router::new().route("/save", post(save)).route("/open", post(open));
    let tenants = Tenants::by_claim(&issuer.auth(), "org_id");
    let client = TestClient::new(app.with_state(Album { files: files.clone(), tenants }));
    let body = "--b\r\nContent-Disposition: form-data; name=\"a\"; filename=\"a.txt\"\r\n\r\nsecret\r\n--b--\r\n";
    let acme = bearer(&issuer, json!("acme"));
    let request = client.post("/save").header("Authorization", &acme);
    let saved: Saved = request.header("Content-Type", "multipart/form-data; boundary=b").body(body).send().await.json();
    assert!(saved.key.starts_with("tenants/acme/"), "{saved:?}");

    let get = async |org: &str, key: String| {
        let request = client.post("/open").header("Authorization", &bearer(&issuer, json!(org)));
        request.json(&Saved { key, ..saved.clone() }).send().await
    };
    assert_eq!(get("acme", saved.key.clone()).await.text(), "secret");
    let name = saved.key.rsplit_once('/').unwrap().1;
    for org in ["bolt", "Acme", "acm", "acme/..", "..", "tenants"] {
        let own = tenant(org).folder();
        for key in [
            saved.key.clone(),
            format!("tenants/{own}/../acme/{name}"),
            format!("tenants/{own}//acme/{name}"),
            format!("tenants/{own}/{name}"),
        ] {
            assert_eq!(get(org, key.clone()).await.status(), 404, "{org}: {key}");
        }
        let other = folder(&files, &tenant(org));
        assert!(other.link(&saved, PATIENCE).await.is_err() && other.remove(&saved.key).await.is_err());
        assert_eq!(other.sweep(Duration::ZERO, async |_: &[String]| Ok(Vec::new())).await.unwrap(), 0);
    }
    assert_eq!(get("acme", saved.key.clone()).await.text(), "secret");
    std::fs::remove_dir_all(dir).unwrap();
}

struct Orders;

impl MigrationName for Orders {
    fn name(&self) -> &str {
        "0001_orders"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Orders {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = format!("CREATE TABLE orders (item text NOT NULL, {TENANT_COLUMN})");
        manager.get_connection().execute_unprepared(&sql).await?;
        protect(manager, "orders").await
    }
}

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(EventTables), Box::new(IdempotencyTable), Box::new(AuditTables::new()), Box::new(Orders)]
    }
}

/// The tables of the framework, whose rows are for the application itself.
const SHARED: [&str; 8] = [
    "public.audit_chain",
    "public.audit_forgotten",
    "public.audit_log",
    "public.audit_waiting",
    "public.idempotency",
    "public.inbox",
    "public.outbox",
    "public.seaql_migrations",
];

/// The owner of the tables, and the database as the application has it.
async fn data() -> (TestDatabase, Database, TenantDatabase) {
    let test = TestDatabase::create().await;
    let owner = test.connect().await;
    owner.migrate::<Migrator>().await.unwrap();
    let db = TenantDatabase::new(&test.connect_bound().await, &SHARED).await.unwrap();
    (test, owner, db)
}

async fn add(db: &DatabaseTransaction, item: &str) -> Result<(), AppError> {
    let insert =
        Statement::from_sql_and_values(DbBackend::Postgres, "INSERT INTO orders (item) VALUES ($1)", [item.into()]);
    db.execute_raw(insert).await.map_err(DataError::from)?;
    Ok(())
}

async fn all(owner: &Database) -> Vec<String> {
    let sql = "SELECT tenant || ' ' || item FROM orders ORDER BY 1";
    sqlx::query_scalar(sql).fetch_all(owner.pool()).await.unwrap()
}

#[derive(Clone)]
struct Shop {
    tenants: Tenants,
    once: Idempotency,
}

impl FromRef<Shop> for Tenants {
    fn from_ref(shop: &Shop) -> Tenants {
        shop.tenants.clone()
    }
}

impl FromRef<Shop> for Idempotency {
    fn from_ref(shop: &Shop) -> Idempotency {
        shop.once.clone()
    }
}

async fn order(tenant: Tenant, once: Once) -> Result<Response, AppError> {
    let work = match once.begin().await? {
        Turn::First(work) => work,
        Turn::Again(answer) => return Ok(answer),
    };
    tenant.enter(work.db()).await?;
    add(work.db(), "cup").await?;
    work.commit((StatusCode::CREATED, format!("a cup for {}", tenant.name()))).await
}

/// The same user, with the same key, for two customers.
#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn requests_that_count_once() {
    let (test, owner, db) = data().await;
    let issuer = TestIssuer::start().await;
    let tenants = Tenants::by_claim(&issuer.auth(), "org_id");
    let once = Idempotency::new(db.without_tenant(), Tenant::with_user);
    let app = Router::new().route("/orders", post(order)).route_layer(tenants.require());
    let client = TestClient::new(app.with_state(Shop { tenants, once }));
    for _ in 0..2 {
        for name in ["acme", "bolt"] {
            let request = client.post("/orders").header("Authorization", &bearer(&issuer, json!(name)));
            let answer = request.header("Idempotency-Key", "k1").body("").send().await;
            assert_eq!((answer.status().as_u16(), answer.text()), (201, &*format!("a cup for {name}")));
        }
    }
    assert_eq!(all(&owner).await, ["acme cup", "bolt cup"]);
    test.remove().await;
}

#[derive(Clone)]
struct Follow {
    tenants: Tenants,
    feed: Feed,
}

impl FromRef<Follow> for Tenants {
    fn from_ref(it: &Follow) -> Tenants {
        it.tenants.clone()
    }
}

#[tokio::test]
async fn pages_that_follow() {
    let issuer = TestIssuer::start().await;
    let feed = Feed::new("orders", FeedConfig::default());
    let follow = async |tenant: Tenant, Path(id): Path<String>, State(it): State<Follow>, events: EventStream| {
        events.follow(&it.feed, &tenant.key(id))
    };
    let tenants = Tenants::by_claim(&issuer.auth(), "org_id");
    let app = Router::new().route("/follow/:id", get(follow));
    let client = TestClient::new(app.with_state(Follow { tenants, feed: feed.clone() }));
    let start = feed.position();
    for name in ["acme", "bolt"] {
        feed.send(&tenant(name).key(7), ironwire_sse::Event::new("order", format!("of {name}."))).await.unwrap();
    }
    let mut io = client.connect();
    let head = format!(
        "GET /follow/7 HTTP/1.1\r\nHost: a\r\nLast-Event-ID: {start}\r\nAuthorization: {}\r\n\r\n",
        bearer(&issuer, json!("bolt"))
    );
    io.write_all(head.as_bytes()).await.unwrap();
    let mut seen = String::new();
    while !seen.contains("of bolt.") {
        let mut part = [0; 1000];
        let count = io.read(&mut part).await.unwrap();
        assert!(count > 0, "{seen}");
        seen += std::str::from_utf8(&part[..count]).unwrap();
    }
    assert!(!seen.contains("acme"), "{seen}");
}

#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn the_audit_log() {
    let (test, owner, db) = data().await;
    let audit = Audit::new(AuditConfig::new("k".repeat(32))).unwrap();
    let running = audit.start(owner.clone());
    for name in ["acme", "bolt"] {
        let transaction = db.begin(&tenant(name)).await.unwrap();
        audit.record(&transaction, Entry::by_itself("test", "ordered").tenant(name)).await.unwrap();
        transaction.commit().await.unwrap();
    }
    let start = Instant::now();
    for name in ["acme", "bolt"] {
        while !matches!(audit.verify(&owner, name, None).await.unwrap(), Ok(it) if it.waiting == 0 && it.head.is_some())
        {
            assert!(start.elapsed() < PATIENCE);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    running.stop().await;
    test.remove().await;
}

struct Copy;

impl Handler for Copy {
    async fn handle(&self, event: &Event, db: &DatabaseTransaction) -> Result<(), AppError> {
        let (tenant, item): (Tenant, String) = Tenant::receive(event, db).await?;
        add(db, &format!("{item} by {}", tenant.name())).await
    }
}

#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL and scripts/nats-server.sh"]
async fn events() {
    let (test, owner, db) = data().await;
    let mut nats = TestNats::new();
    nats.start().await;
    let config = MessagingConfig { pause: Duration::from_millis(50), ..MessagingConfig::new(&nats.url) };
    let messaging = Messaging::connect(&config).await.unwrap();
    let relay = messaging.start_relay(db.without_tenant().clone());
    let consumer = messaging.start_consumer("copy", "orders.>", db.without_tenant().clone(), Copy);
    for name in ["acme", "bolt"] {
        let transaction = db.begin(&tenant(name)).await.unwrap();
        assert!(tenant("other").publish(&transaction, "orders.placed", &"x").await.is_err());
        tenant(name).publish(&transaction, "orders.placed", &"cup").await.unwrap();
        transaction.commit().await.unwrap();
    }
    let start = Instant::now();
    while all(&owner).await != ["acme cup by acme", "bolt cup by bolt"] {
        assert!(start.elapsed() < PATIENCE, "{:?}", all(&owner).await);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    consumer.stop().await;
    relay.stop().await;
    test.remove().await;
}

/// One `Tenants` lets the request pass, and another one is in the state.
#[tokio::test]
async fn one_request_has_one_customer() {
    let issuer = TestIssuer::start().await;
    let [org, team] = ["org_id", "team"].map(|it| Tenants::by_claim(&issuer.auth(), it));
    let show = async |tenant: Tenant| tenant.name().to_string();
    let inside = Router::new().route("/", get(show)).route_layer(org.require()).with_state(team.clone());
    let around = Router::new().route("/", get(async || "in")).route_layer(org.require()).route_layer(team.require());
    for client in [TestClient::new(inside), TestClient::new(around.with_state(()))] {
        for (name, status) in [("acme", 200), ("bolt", 500)] {
            let token = issuer.token(json!({ "sub": "ada", "org_id": "acme", "team": name }));
            assert_eq!(ask(&client, "/", &format!("Bearer {token}")).await.status(), status, "{name}");
        }
    }
}

/// One `Auth` for all, as an application has it.
#[tokio::test]
async fn nobody_is_signed_in_without_a_way() {
    let app = Router::new()
        .route("/", get(async |_: Tenant| ()))
        .with_state(Tenants::by(&Auth::new(), |_| Some("acme".into())));
    assert_eq!(TestClient::new(app).get("/").send().await.status(), 401);
}
