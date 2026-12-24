//! Requests that come twice, at once, changed, and while the process is killed, on a real PostgreSQL.

use bytes::Buf;
use ironwire_data::sea_orm::ConnectionTrait;
use ironwire_data::sea_orm_migration::prelude::*;
use ironwire_data::testing::TestDatabase;
use ironwire_data::{DataConfig, DataError, Database, sqlx};
use ironwire_idempotency::{Idempotency, IdempotencyTable, Once, Turn};
use ironwire_security::testing::TestIssuer;
use ironwire_test::{TestClient, TestResponse};
use ironwire_web::{
    App, AppError, Bytes, Config, FromRef, FromRequest, HeaderMap, Request, Response, Router, Server, State, StatusCode,
    TlsConfig, Version, measure, post,
};
use std::io::Read;
use std::marker::PhantomData;
use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

struct Payments;

impl MigrationName for Payments {
    fn name(&self) -> &str {
        "0001_payments"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Payments {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "CREATE TABLE payments (id bigserial PRIMARY KEY, what text NOT NULL)";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }
}

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(IdempotencyTable), Box::new(Payments)]
    }
}

#[derive(Clone)]
struct Pay {
    idempotency: Idempotency,
    /// How often the work was begun, also by those that came to nothing.
    begun: Arc<AtomicUsize>,
}

impl FromRef<Pay> for Idempotency {
    fn from_ref(pay: &Pay) -> Idempotency {
        pay.idempotency.clone()
    }
}

/// The body says how it goes: `slow`, `fail`, `refuse`, `long` or anything else.
async fn pay(State(pay): State<Pay>, headers: HeaderMap, once: Once, body: String) -> Result<Response, AppError> {
    let work = match once.begin().await? {
        Turn::First(work) => work,
        Turn::Again(answer) => return Ok(answer),
    };
    let number = pay.begun.fetch_add(1, Ordering::Relaxed);
    // Fine for the keys of these tests, and nowhere else.
    let sql = format!("INSERT INTO payments (what) VALUES ('{}')", headers["idempotency-key"].to_str().unwrap());
    work.db().execute_unprepared(&sql).await.map_err(DataError::from)?;
    match body.as_str() {
        "slow" => tokio::time::sleep(Duration::from_millis(700)).await,
        "fail" if number == 0 => return Err(AppError::internal("on purpose")),
        "refuse" if number == 0 => return work.commit((StatusCode::PAYMENT_REQUIRED, "no money")).await,
        "long" => return work.commit("x".repeat(2000)).await,
        _ => {}
    }
    let mut headers = HeaderMap::new();
    headers.insert("location", format!("/payments/{number}").parse().unwrap());
    work.commit((StatusCode::CREATED, headers, format!("payment {number}"))).await
}

fn app(idempotency: Idempotency) -> App {
    let router = Router::new().route("/payments", post(pay).put(pay)).route("/others/:id", post(pay));
    router.with_state(Pay { idempotency, begun: Arc::default() })
}

/// Each client is who it says in `X-Client`: enough for a test, and for nothing else.
fn named(db: &Database) -> Idempotency {
    Idempotency::new(db, |request| Some(request.headers().get("x-client")?.to_str().ok()?.to_string()))
}

async fn database() -> (TestDatabase, Database) {
    let test = TestDatabase::create().await;
    let db = test.connect().await;
    db.migrate::<Migrator>().await.unwrap();
    (test, db)
}

async fn count(db: &Database, table: &str) -> i64 {
    let sql = sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}"));
    sqlx::query_scalar(sql).fetch_one(db.pool()).await.unwrap()
}

async fn ask(client: &TestClient, key: &str, body: &str) -> TestResponse {
    client.post("/payments").header("X-Client", "ada").header("Idempotency-Key", key).body(body).send().await
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn the_same_again() {
    let (test, db) = database().await;
    let client = TestClient::new(app(named(&db)));
    let first = ask(&client, "a", "10").await;
    assert_eq!((first.status().as_u16(), first.text()), (201, "payment 0"));
    assert!(first.headers().get("idempotency-replayed").is_none());
    for _ in 0..3 {
        let again = ask(&client, "a", "10").await;
        assert_eq!((again.status().as_u16(), again.text()), (201, "payment 0"));
        assert_eq!((again.header("location"), again.header("idempotency-replayed")), ("/payments/0", "true"));
        assert_ne!(again.header("x-request-id"), first.header("x-request-id"), "it is an answer of its own");
    }
    // Another instance knows it too.
    let other = TestClient::new(app(named(&db)));
    assert_eq!(ask(&other, "a", "10").await.text(), "payment 0");
    assert_eq!(count(&db, "payments").await, 1);

    // Another body, query or type of the body is another request.
    assert_eq!(ask(&client, "a", "11").await.status(), 422);
    let send = |method: &str, target: &str, who: &str, kind: &str| {
        let request = client.request(method, target).header("X-Client", who).header("Idempotency-Key", "a");
        request.header("Content-Type", kind).body("10").send()
    };
    assert_eq!(send("POST", "/payments?twice=1", "ada", "").await.status(), 422);
    assert_eq!(send("POST", "/payments", "ada", "text/csv").await.status(), 422);
    assert_eq!(count(&db, "payments").await, 1);
    // And with another user, method or path it is another key.
    for (number, (method, target, who)) in
        [("POST", "/payments", "bob"), ("PUT", "/payments", "ada"), ("POST", "/others/1", "ada"), ("POST", "/others/2", "ada")]
            .into_iter()
            .enumerate()
    {
        let answer = send(method, target, who, "").await;
        assert_eq!((answer.status().as_u16(), answer.text()), (201, &*format!("payment {}", number + 1)));
    }
    assert_eq!(count(&db, "payments").await, 5);
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn what_is_refused() {
    let (test, db) = database().await;
    let client = TestClient::new(app(named(&db)));
    let without = client.post("/payments").header("X-Client", "ada").body("10").send().await;
    assert_eq!(without.status(), 400);
    assert_eq!(ask(&client, "", "10").await.status(), 400);
    assert_eq!(ask(&client, &"a".repeat(256), "10").await.status(), 400);
    let nobody = client.post("/payments").header("Idempotency-Key", "a").body("10").send().await;
    assert_eq!(nobody.status(), 401);
    assert_eq!((count(&db, "payments").await, count(&db, "idempotency").await), (0, 0));

    test.remove().await;
}

/// Takes the body in a way of its own.
struct Mine;

impl<S: Sync> FromRequest<S> for Mine {
    type Rejection = AppError;

    const TAKES_BODY: bool = true;

    async fn from_request(request: &mut Request, _: &S) -> Result<Mine, AppError> {
        std::mem::take(request.body_mut());
        Ok(Mine)
    }
}

/// Takes the body by means of `T`, and does not say so.
struct Silent<T>(PhantomData<T>);

impl<S: Sync, T: FromRequest<S>> FromRequest<S> for Silent<T> {
    type Rejection = T::Rejection;

    async fn from_request(request: &mut Request, state: &S) -> Result<Silent<T>, T::Rejection> {
        T::from_request(request, state).await.map(|_| Silent(PhantomData))
    }
}

/// `Once` after the argument that takes the body could not compare it, and before it, it does. For each
/// version of HTTP, with bodies whose length nobody says before.
#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn the_body_belongs_to_it() {
    let (test, db) = database().await;
    let router = Router::new()
        .route("/payments", post(pay))
        .route("/bytes", post(async |_: Bytes, _: Once| "taken"))
        .route("/text", post(async |_: Result<String, AppError>, _: Once| "taken"))
        .route("/request", post(async |_: Request, _: Once| "taken"))
        .route("/mine", post(async |_: Mine, _: Once| "taken"))
        .route("/silent", post(async |_: Silent<Bytes>, _: Once| "taken"))
        .route("/silent-request", post(async |_: Silent<Request>, _: Once| "taken"))
        .route("/twice", post(async |_: Once, _: Once, body: Bytes| body));
    let router = router.with_state(Pay { idempotency: named(&db), begun: Arc::default() });
    let server = Secure::start(router).await;
    for version in [Version::HTTP_11, Version::HTTP_2, Version::HTTP_3] {
        let key = format!("{version:?}");
        for path in ["/bytes", "/text", "/request", "/mine", "/silent", "/silent-request"] {
            assert_eq!(server.post(version, path, &key, "10").await.0, 500, "{version:?} {path}");
        }
        assert_eq!(server.post(version, "/twice", &key, "10").await, (200, "10".into()), "{version:?}");
        let first = server.post(version, "/payments", &key, "10").await;
        assert_eq!(first.0, 201, "{version:?}");
        assert_eq!(server.post(version, "/payments", &key, "10").await, first, "{version:?}");
        assert_eq!(server.post(version, "/payments", &key, "11").await.0, 422, "{version:?}");
    }
    assert_eq!(count(&db, "payments").await, 3);
    server.task.abort();
    test.remove().await;
}

/// A server with a certificate, which has all versions of HTTP.
struct Secure {
    address: SocketAddr,
    roots: RootCertStore,
    task: tokio::task::JoinHandle<()>,
}

impl Secure {
    async fn start(app: App) -> Secure {
        let folder = std::env::temp_dir().join(format!("ironwire-once-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let own = rcgen::generate_simple_self_signed(["localhost".to_string()]).unwrap();
        std::fs::write(folder.join("cert"), own.cert.pem()).unwrap();
        std::fs::write(folder.join("key"), own.signing_key.serialize_pem()).unwrap();
        let mut tls = TlsConfig::new(folder.join("cert"), folder.join("key"));
        tls.http3 = true;
        let server = Server::with_tls(app, Config { access_log: false, ..Config::default() }, &tls).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        let listener = TcpListener::bind("127.0.0.4:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(own.cert.der().clone()).unwrap();
        Secure { address, roots, task: tokio::spawn(server.serve(listener, std::future::pending())) }
    }

    /// Without `Content-Length`.
    async fn post(&self, version: Version, path: &str, key: &str, body: &'static str) -> (u16, String) {
        let ask = async {
            let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()));
            let config = config.with_safe_default_protocol_versions().unwrap();
            let mut config = config.with_root_certificates(self.roots.clone()).with_no_client_auth();
            let name = match version {
                Version::HTTP_3 => "h3",
                Version::HTTP_2 => "h2",
                _ => "http/1.1",
            };
            config.alpn_protocols = vec![name.into()];
            let request = http::Request::post(format!("https://localhost{path}"));
            let request = request.header("x-client", "ada").header("idempotency-key", key).body(()).unwrap();
            let mut all = Vec::new();
            if version == Version::HTTP_3 {
                let config = quinn::crypto::rustls::QuicClientConfig::try_from(config).unwrap();
                let endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
                let config = quinn::ClientConfig::new(Arc::new(config));
                let conn = endpoint.connect_with(config, self.address, "localhost").unwrap().await.unwrap();
                let (mut driver, mut client) = h3::client::new(h3_quinn::Connection::new(conn)).await.unwrap();
                tokio::spawn(async move { drop(driver.wait_idle().await) });
                let mut stream = client.send_request(request).await.unwrap();
                stream.send_data(Bytes::from_static(body.as_bytes())).await.unwrap();
                stream.finish().await.unwrap();
                let status = stream.recv_response().await.unwrap().status().as_u16();
                while let Some(data) = stream.recv_data().await.unwrap() {
                    data.reader().read_to_end(&mut all).unwrap();
                }
                return (status, String::from_utf8(all).unwrap());
            }
            let stream = TcpStream::connect(self.address).await.unwrap();
            let name = ServerName::try_from("localhost").unwrap();
            let mut stream = TlsConnector::from(Arc::new(config)).connect(name, stream).await.unwrap();
            if version == Version::HTTP_2 {
                let (client, connection) = h2::client::handshake(stream).await.unwrap();
                tokio::spawn(connection);
                let (response, mut sending) = client.ready().await.unwrap().send_request(request, false).unwrap();
                sending.send_data(Bytes::from_static(body.as_bytes()), true).unwrap();
                let response = response.await.unwrap();
                let status = response.status().as_u16();
                let mut body = response.into_body();
                while let Some(data) = body.data().await {
                    all.extend_from_slice(&data.unwrap());
                }
                return (status, String::from_utf8(all).unwrap());
            }
            let request = format!(
                "POST {path} HTTP/1.1\r\nHost: localhost\r\nX-Client: ada\r\nIdempotency-Key: {key}\r\n\
                 Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
                body.len()
            );
            stream.write_all(request.as_bytes()).await.unwrap();
            stream.read_to_end(&mut all).await.unwrap();
            let all = String::from_utf8(all).unwrap();
            let (head, body) = all.split_once("\r\n\r\n").unwrap();
            (head[9..12].parse().unwrap(), body.to_string())
        };
        tokio::time::timeout(Duration::from_secs(20), ask).await.unwrap()
    }
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn users_of_a_provider() {
    let (test, db) = database().await;
    let issuer = TestIssuer::start().await;
    let client = TestClient::new(app(Idempotency::for_users(&db, &issuer.auth())));
    let ask = |who: &str| {
        let request = client.post("/payments").header("Idempotency-Key", "a").header("Authorization", &issuer.bearer(who, &[]));
        request.body("10").send()
    };
    assert_eq!(ask("ada").await.text(), "payment 0");
    assert_eq!(ask("bob").await.text(), "payment 1", "a key of ada says nothing to bob");
    assert_eq!(ask("ada").await.text(), "payment 0");
    let nobody = client.post("/payments").header("Idempotency-Key", "a").body("10").send().await;
    assert_eq!(nobody.status(), 401);

    // Somebody else, whom another provider calls ada.
    let other = TestIssuer::start().await;
    let client = TestClient::new(app(Idempotency::for_users(&db, &other.auth())));
    let request = client.post("/payments").header("Idempotency-Key", "a").header("Authorization", &other.bearer("ada", &[]));
    let answer = request.body("10").send().await;
    assert_eq!((answer.status().as_u16(), answer.headers().get("idempotency-replayed")), (201, None));
    assert_eq!(count(&db, "payments").await, 3);
    test.remove().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs PostgreSQL"]
async fn many_at_once() {
    let counted = |result: &str| {
        let is_it = |it: &&measure::Reading| it.metric == &measure::ONCE && it.labels[0].1 == result;
        measure::read().iter().find(is_it).map_or(0.0, |it| it.value)
    };
    let (test, db) = database().await;
    let client = Arc::new(TestClient::new(app(named(&db))));
    let asked: Vec<_> = (0..20)
        .map(|_| {
            let client = client.clone();
            tokio::spawn(async move { ask(&client, "a", "slow").await })
        })
        .collect();
    let (mut done, mut early) = (0, 0.0);
    for one in asked {
        let answer = one.await.unwrap();
        match answer.status().as_u16() {
            201 => done += 1,
            409 => {
                assert_eq!(answer.header("retry-after"), "1");
                early += 1.0;
            }
            other => panic!("{other}: {}", answer.text()),
        }
    }
    assert!(done >= 1);
    assert_eq!(count(&db, "payments").await, 1);
    assert_eq!(ask(&client, "a", "slow").await.text(), "payment 0");
    // Other tests are counted too.
    assert!(counted("first") >= 1.0 && counted("again") >= 1.0 && early > 0.0 && counted("too_soon") >= early);
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn what_failed_can_be_tried_again() {
    let (test, db) = database().await;
    for (how, status) in [("fail", 500), ("refuse", 402)] {
        let client = TestClient::new(app(named(&db)));
        assert_eq!(ask(&client, how, how).await.status(), status);
        assert_eq!(count(&db, "payments").await, 0, "it is undone: {how}");
        assert_eq!(ask(&client, how, how).await.status(), 201);
        assert_eq!(ask(&client, how, how).await.header("idempotency-replayed"), "true");
        assert_eq!(count(&db, "payments").await, 1);
        sqlx::query("DELETE FROM payments").execute(db.pool()).await.unwrap();
    }
    // An answer that is too long to be kept is an error, and not a payment without an answer.
    let client = TestClient::new(app(named(&db).with_longest_answer(1000)));
    assert_eq!(ask(&client, "long", "long").await.status(), 500);
    assert_eq!(count(&db, "payments").await, 0);
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn answers_end() {
    let (test, db) = database().await;
    let client = TestClient::new(app(named(&db).keep_for(Duration::from_millis(500))));
    assert_eq!(ask(&client, "a", "10").await.text(), "payment 0");
    assert_eq!(ask(&client, "a", "10").await.text(), "payment 0");
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(ask(&client, "a", "10").await.text(), "payment 1", "after its time it counts again");
    tokio::time::sleep(Duration::from_millis(700)).await;
    // Each instance deletes what is old, after the first answer that it keeps.
    let other = TestClient::new(app(named(&db)));
    assert_eq!(ask(&other, "b", "10").await.status(), 201);
    let mut left = 2;
    for _ in 0..50 {
        left = count(&db, "idempotency").await;
        if left == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(left, 1);
    test.remove().await;
}

/// The server that `killed_at_every_moment` kills. By itself this test does nothing.
#[tokio::test]
async fn runs_until_it_is_killed() {
    let (Ok(url), Ok(address)) = (std::env::var("ONCE_DATABASE"), std::env::var("ONCE_ADDRESS")) else { return };
    let config = DataConfig { pool_size: 1, ..DataConfig::new(url) };
    let db = Database::connect(&config).await.unwrap();
    let config = Config { address: address.parse().unwrap(), ..Config::default() };
    Server::new(app(named(&db)), config).run().await.unwrap();
}

/// Between the server and PostgreSQL. It kills the server at one of the messages.
struct Between {
    port: u16,
    server: Arc<Mutex<Option<Child>>>,
    /// Counts only while a request is there, and not the messages of a connection that begins.
    is_counting: Arc<AtomicBool>,
    seen: Arc<AtomicUsize>,
    /// At which message, and whether that still arrives.
    at: Arc<Mutex<(usize, bool)>>,
}

impl Between {
    async fn start(database: String) -> Between {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let between = Between {
            port: listener.local_addr().unwrap().port(),
            server: Arc::default(),
            is_counting: Arc::default(),
            seen: Arc::default(),
            at: Arc::new(Mutex::new((usize::MAX, false))),
        };
        let (server, is_counting, seen, at) =
            (between.server.clone(), between.is_counting.clone(), between.seen.clone(), between.at.clone());
        tokio::spawn(async move {
            loop {
                let (near, _) = listener.accept().await.unwrap();
                let far = TcpStream::connect(&database).await.unwrap();
                let ((near_in, near_out), (far_in, far_out)) = (near.into_split(), far.into_split());
                for (mut from, mut to) in [(near_in, far_out), (far_in, near_out)] {
                    let (server, is_counting, seen, at) = (server.clone(), is_counting.clone(), seen.clone(), at.clone());
                    tokio::spawn(async move {
                        let mut buffer = vec![0; 64 << 10];
                        while let Ok(length @ 1..) = from.read(&mut buffer).await {
                            let (is_now, arrives) = {
                                let at = at.lock().unwrap();
                                let counts = is_counting.load(Ordering::SeqCst);
                                (counts && seen.fetch_add(1, Ordering::SeqCst) == at.0, at.1)
                            };
                            if is_now && !arrives {
                                kill(&server);
                                break;
                            }
                            if to.write_all(&buffer[..length]).await.is_err() {
                                break;
                            }
                            if is_now {
                                kill(&server);
                            }
                        }
                    });
                }
            }
        });
        between
    }

    /// Starts the server, and waits until it answers.
    async fn serve(&self, url: &str) -> String {
        let address = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().to_string();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "runs_until_it_is_killed", "--nocapture"])
            .env("ONCE_DATABASE", url)
            .env("ONCE_ADDRESS", &address)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        *self.server.lock().unwrap() = Some(child);
        for _ in 0..200 {
            if TcpStream::connect(&address).await.is_ok() {
                return address;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the server does not answer");
    }
}

impl Drop for Between {
    fn drop(&mut self) {
        kill(&self.server);
    }
}

/// With SIGKILL: it can do nothing any more.
fn kill(server: &Mutex<Option<Child>>) {
    if let Some(mut child) = server.lock().unwrap().take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// The status and the body, or None if the server was gone before it had said all.
async fn over_the_wire(address: &str, key: &str) -> Option<(u16, String)> {
    let mut socket = TcpStream::connect(address).await.ok()?;
    let text = format!(
        "POST /payments HTTP/1.1\r\nHost: x\r\nX-Client: ada\r\nIdempotency-Key: {key}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n10"
    );
    socket.write_all(text.as_bytes()).await.ok()?;
    let mut bytes = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), socket.read_to_end(&mut bytes)).await.expect("an answer").ok()?;
    let text = String::from_utf8(bytes).unwrap();
    let (head, body) = text.split_once("\r\n\r\n")?;
    Some((head.split(' ').nth(1)?.parse().ok()?, body.to_string()))
}

/// The server is killed before and after each message between it and the database. The client then asks again,
/// until it has an answer: there is one payment, whatever the moment was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs PostgreSQL"]
async fn killed_at_every_moment() {
    let (test, db) = database().await;
    let url = test.config.url.clone();
    let (start, rest) = url.split_once('@').unwrap();
    let (host, name) = rest.split_once('/').unwrap();
    let between = Between::start(host.to_string()).await;
    let through = format!("{start}@127.0.0.1:{}/{name}", between.port);

    let (mut kills, mut paid_without_an_answer) = (0, 0);
    for arrives in [false, true] {
        for moment in 0.. {
            assert!(moment < 200, "it does not end");
            let key = format!("{moment}-{arrives}");
            let address = between.serve(&through).await;
            *between.at.lock().unwrap() = (moment, arrives);
            between.seen.store(0, Ordering::SeqCst);
            between.is_counting.store(true, Ordering::SeqCst);
            let first = over_the_wire(&address, &key).await;
            let was_killed = {
                let _none_now = between.at.lock().unwrap();
                between.is_counting.store(false, Ordering::SeqCst);
                between.seen.load(Ordering::SeqCst) > moment
            };
            // The answer can be there before the kill, which comes for sure.
            while was_killed && between.server.lock().unwrap().is_some() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            kills += usize::from(was_killed);

            // PostgreSQL ends the work of a client that is gone, but not in the same moment.
            let mut paid = 0;
            let address = if was_killed { between.serve(&through).await } else { address };
            let answer = 'again: {
                for _ in 0..100 {
                    paid = Ord::max(paid, payments(&db, &key).await);
                    match over_the_wire(&address, &key).await.expect("nobody kills it now") {
                        (409, _) => tokio::time::sleep(Duration::from_millis(50)).await,
                        answer => break 'again answer,
                    }
                }
                panic!("it stays busy");
            };
            paid_without_an_answer += usize::from(paid == 1 && first.is_none());
            assert_eq!(answer.0, 201, "{key}: {answer:?}");
            if let Some(first) = &first {
                assert_eq!(*first, answer, "{key}: two answers");
            }
            assert_eq!(payments(&db, &key).await, 1, "{key}");
            assert!(over_the_wire(&address, &key).await.is_some_and(|it| it == answer), "{key}");
            kill(&between.server);
            if !was_killed {
                break;
            }
        }
    }
    println!("{kills} kills, of which {paid_without_an_answer} after the work was done and before anybody knew");
    assert!(kills >= 10, "{kills}: they did not hit the request");
    assert!(paid_without_an_answer >= 1, "the worst moment was not among them");
    drop(between);
    test.remove().await;
}

/// How often the work of this key was done.
async fn payments(db: &Database, key: &str) -> i64 {
    let sql = "SELECT count(*) FROM payments WHERE what = $1";
    sqlx::query_scalar(sql).bind(key).fetch_one(db.pool()).await.unwrap()
}
