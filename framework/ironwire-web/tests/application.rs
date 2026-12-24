//! What an application sees and answers: arguments, routes, middleware, errors.

use ironwire_test::TestClient;
use ironwire_web::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone)]
struct Everything {
    count: Arc<AtomicUsize>,
    name: Name,
}

#[derive(Clone)]
struct Name(&'static str);

impl FromRef<Everything> for Name {
    fn from_ref(state: &Everything) -> Name {
        state.name.clone()
    }
}

fn client<S: Clone + Send + Sync + 'static>(router: Router<S>, state: S) -> TestClient {
    TestClient::new(router.with_state(state))
}

#[derive(Debug, Deserialize, Serialize)]
struct Item {
    name: String,
    price: u32,
    #[serde(default)]
    tags: Vec<Tag>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Tag {
    label: String,
}

impl Validate for Item {
    fn validate(&self, invalid: &mut Invalid) {
        invalid.check(!self.name.is_empty(), "name", "must not be empty");
        invalid.check(self.price <= 1000, "price", "must be at most 1000");
        if let Some(first) = self.tags.first() {
            invalid.nested("tags[0]", first);
        }
    }
}

impl Validate for Tag {
    fn validate(&self, invalid: &mut Invalid) {
        invalid.check(self.label != "bad", "label", "must not be bad");
    }
}

#[tokio::test]
async fn arguments() {
    let router = Router::new()
        .route("/count", post(async |State(it): State<Everything>| (it.count.fetch_add(1, Ordering::SeqCst) + 1).to_string()))
        .route("/name", get(async |State(Name(name)): State<Name>| name))
        .route("/add/:a/:b", get(async |Path((a, b)): Path<(u32, u32)>| (a + b).to_string()))
        .route("/query", get(async |Query(it): Query<std::collections::BTreeMap<String, String>>| Json(it)))
        .route("/text", post(async |text: String| text.to_uppercase()))
        .route("/bytes", post(async |bytes: Bytes| bytes.len().to_string()))
        .route("/parts", get(async |method: Method, uri: Uri, headers: HeaderMap| {
            format!("{method} {uri} {:?}", headers.get("x-a").unwrap())
        }))
        .route("/id", get(async |RequestId(id): RequestId| id.to_string()))
        .route("/tried", get(async |it: Result<Query<Item>, AppError>| it.unwrap_err().fields()[0].field.clone()));
    let state = Everything { count: Arc::default(), name: Name("Ironwire") };
    let client = client(router, state);
    assert_eq!(client.post("/count").send().await.text(), "1");
    assert_eq!(client.post("/count").send().await.text(), "2");
    assert_eq!(client.get("/name").send().await.text(), "Ironwire");
    assert_eq!(client.get("/add/2/40").send().await.text(), "42");
    let query: Value = client.get("/query?a=1&b=%C3%A9+%2F").send().await.json();
    assert_eq!(query, json!({"a": "1", "b": "é /"}));
    assert_eq!(client.post("/text").body("abc").send().await.text(), "ABC");
    assert_eq!(client.post("/text").body([0xff]).send().await.status(), 400);
    assert_eq!(client.post("/bytes").body([0, 1, 255]).send().await.text(), "3");
    let parts = client.get("/parts?q").header("X-A", "b").send().await;
    assert_eq!(parts.text(), "GET /parts?q \"b\"");
    assert_eq!(client.get("/tried").send().await.text(), "name");

    let response = client.get("/id").header("X-Request-Id", "abc-1.2").send().await;
    assert_eq!((response.text(), response.header("x-request-id")), ("abc-1.2", "abc-1.2"));
    // One that could confuse a log is replaced.
    let response = client.get("/id").header("X-Request-Id", "a b").send().await;
    assert_ne!(response.text(), "a b");
    assert_eq!(response.text(), response.header("x-request-id"));
    let other = client.get("/id").send().await;
    assert_ne!(response.text(), other.text());

    let bad = client.get("/add/2/x").send().await;
    assert_eq!(bad.status(), 400);
    let wanted = json!({
        "type": "about:blank",
        "title": "Bad Request",
        "status": 400,
        "detail": "The path is not valid.",
        "errors": [{"field": "b", "message": "must be a whole number in range"}],
    });
    assert_eq!(bad.json::<Value>(), wanted);
}

#[tokio::test]
async fn json_bodies() {
    let router = Router::new()
        .route("/items", post(async |Json(it): Json<Item>| (StatusCode::CREATED, [("location", "/items/1")], Json(it))))
        .route("/valid", post(async |Valid(Json(it)): Valid<Json<Item>>| it.name));
    let client = client(router, ());
    let good = json!({"name": "a", "price": 5, "tags": [{"label": "b"}]});
    let response = client.post("/items").json(&good).send().await;
    assert_eq!(response.status(), 201);
    assert_eq!(response.header("content-type"), "application/json");
    assert_eq!(response.header("location"), "/items/1");
    assert_eq!(response.json::<Value>(), good);

    let send = |kind: &'static str, body: &'static str| {
        let request = client.post("/items").header("Content-Type", kind).body(body);
        async move { request.send().await }
    };
    let good = r#"{"name":"a","price":5,"other":null}"#;
    assert_eq!(send("application/json; charset=utf-8", good).await.status(), 201);
    assert_eq!(send("application/merge-patch+json", good).await.status(), 201);
    assert_eq!(send("text/plain", good).await.status(), 415);
    assert_eq!(client.post("/items").body(good).send().await.status(), 415);
    for broken in ["", "{", "nope", r#"{"name":"a","price":5} x"#, "{\"name\":\"\u{1}\"}"] {
        let response = send("application/json", broken).await;
        assert_eq!((response.status().as_u16(), response.header("content-type")), (400, "application/problem+json"));
    }
    for (body, field, message) in [
        (r#"{"price":5}"#, "name", "is required"),
        (r#"{"name":"a","price":"5"}"#, "price", "has the wrong type"),
        (r#"{"name":"a","price":-5}"#, "price", "is out of range"),
        (r#"{"name":"a","price":5,"price":6}"#, "price", "is given twice"),
        (r#"{"name":"a","price":5,"tags":[{"label":"b"},{}]}"#, "tags[1].label", "is required"),
        (r#"{"name":"a","price":5,"tags":[{"label":"b"},7]}"#, "tags[1]", "has the wrong type"),
        (r#"{"name":"a","price":5,"tags":[{"label":"b","x":1}]}"#, "tags[0].x", "is not known"),
        ("5", "", "has the wrong type"),
        ("[]", "", "has the wrong length"),
        ("null", "", "has the wrong type"),
    ] {
        let response = send("application/json", body).await;
        assert_eq!(response.status(), 422, "{body}");
        let problem: Value = response.json();
        assert_eq!(problem["errors"], json!([{"field": field, "message": message}]), "{body}");
        // The name of a type is not for the client.
        assert!(!response.text().contains("Item") && !response.text().contains("u32"));
    }

    // Every rule that is broken is listed.
    let bad = json!({"name": "", "price": 1001, "tags": [{"label": "bad"}]});
    let response = client.post("/valid").json(&bad).send().await;
    assert_eq!(response.status(), 422);
    let wanted = json!([
        {"field": "name", "message": "must not be empty"},
        {"field": "price", "message": "must be at most 1000"},
        {"field": "tags[0].label", "message": "must not be bad"},
    ]);
    assert_eq!(response.json::<Value>()["errors"], wanted);
}

fn failing() -> Router {
    async fn io() -> Result<(), AppError> {
        Err(std::io::Error::other("the password is hunter2"))?
    }
    async fn panics() {
        panic!("the password is hunter2")
    }
    async fn slow() {
        tokio::time::sleep(Duration::from_secs(3600)).await
    }
    async fn gone() -> AppError {
        AppError::new(StatusCode::GONE).with_detail("It is gone.").with_cause("the password is hunter2")
    }
    Router::new()
        .route("/io", get(io))
        .route("/panic", get(panics))
        .route("/slow", get(slow))
        .route("/gone", get(gone))
        .route("/header", get(async || ([("x-a", "b\r\nx-c: d")], "e")))
}

#[tokio::test(start_paused = true)]
async fn errors_do_not_leak() {
    let default = client(failing(), ());
    let mapped = client(failing().on_error(|error| (error.status(), format!("error {}", error.status().as_u16()))), ());
    for (path, status) in [
        ("/io", 500),
        ("/panic", 500),
        ("/slow", 503),
        ("/gone", 410),
        ("/header", 500),
        ("/none", 404),
    ] {
        let response = default.get(path).send().await;
        assert_eq!(response.status(), status, "{path}");
        assert_eq!(response.header("content-type"), "application/problem+json");
        assert_eq!(response.json::<Value>()["status"], status);
        assert!(!response.text().contains("hunter2"), "{}", response.text());

        let response = mapped.get(path).send().await;
        assert_eq!((response.status().as_u16(), response.text()), (status, &*format!("error {status}")));
    }
    // Also for what the server refuses before there is a request.
    let answer = mapped.raw(b"GET / HTTP/1.1\r\n\r\n").await;
    assert!(answer.ends_with(b"\r\n\r\nerror 400"));
}

#[tokio::test]
async fn routes() {
    async fn show(method: Method, Path(id): Path<String>) -> String {
        format!("{method} {id}")
    }
    let inner = Router::new().route("/", get(async || "list")).route("/:id", get(show).delete(show));
    let router = Router::new()
        .route("/items/:id/parts/:part", get(async |Path(it): Path<(String, String)>| format!("{it:?}")))
        .nest("/items", inner)
        // After `/items/:id`, but more exact.
        .route("/items/new", get(async || "new"))
        .route("/odd", on(Method::from_bytes(b"BREW").unwrap(), async || "tea"));
    let client = client(router, ());
    for (path, text) in [
        ("/items", "list"),
        ("/items?a=/b", "list"),
        ("/items/new", "new"),
        ("/items/7", "GET 7"),
        ("/items/a%20b", "GET a b"),
        ("/items/7/parts/8", "(\"7\", \"8\")"),
        ("http://other/items/7", "GET 7"),
    ] {
        let response = client.get(path).send().await;
        assert_eq!((response.status().as_u16(), response.text()), (200, text), "{path}");
    }
    for path in ["/", "/items/", "/items/7/", "/items/7/parts", "/ITEMS", "/items//parts/8", "//items"] {
        assert_eq!(client.get(path).send().await.status(), 404, "{path}");
    }
    assert_eq!(client.get("/items/a%2Fb").send().await.status(), 400);
    assert_eq!(client.delete("/items/new").send().await.text(), "DELETE new");
    assert_eq!(client.request("BREW", "/odd").send().await.text(), "tea");

    let response = client.post("/items/7").send().await;
    assert_eq!((response.status().as_u16(), response.header("allow")), (405, "DELETE, GET, HEAD"));
    let response = client.get("/odd").send().await;
    assert_eq!((response.status().as_u16(), response.header("allow")), (405, "BREW"));

    // The path does not matter for a method that nothing here knows.
    for path in ["/items/7", "/none"] {
        assert_eq!(client.request("STEEP", path).send().await.status(), 501);
    }

    let response = client.request("HEAD", "/items").send().await;
    assert_eq!((response.status().as_u16(), response.header("content-length")), (200, "4"));
    assert_eq!(client.request("HEAD", "/odd").send().await.status(), 405);
}

fn panics(make: impl FnOnce() + std::panic::UnwindSafe) -> String {
    *std::panic::catch_unwind(make).unwrap_err().downcast::<String>().unwrap()
}

#[test]
fn bad_routes_panic_at_the_start() {
    let nothing = async || ();
    for (pattern, why) in [
        ("items", "does not start"),
        ("/a b", "cannot have"),
        ("/a\nGET /b", "cannot have"),
        ("/{id}", "`/users/:id`"),
        ("/:", "no valid name"),
        ("/:a/:a", "same name"),
    ] {
        let text = panics(move || drop(Router::<()>::new().route(pattern, get(nothing))));
        assert!(text.contains(why), "{text}");
    }
    let twice = move || {
        let router = Router::new().route("/a/:b", get(nothing)).route("/x", get(nothing));
        drop(router.route("/a/:c", post(nothing).get(nothing)).with_state(()));
    };
    assert_eq!(panics(twice), "two routes for GET /a/:b and /a/:c");
}

#[tokio::test]
async fn safe_headers() {
    let own = [("cache-control", "max-age=60"), ("x-frame-options", "SAMEORIGIN"), ("content-security-policy", "a")];
    let app = Router::new()
        .route("/", get(async || "page"))
        .route("/own", get(move || std::future::ready((own, "page"))))
        .route("/cookie", get(async || ([("set-cookie", "a=b")], "page")))
        .layer(SafeHeaders);
    let client = client(app, ());
    for path in ["/", "/none", "/cookie", "/own"] {
        let answer = client.get(path).send().await;
        assert_eq!(answer.header("x-content-type-options"), "nosniff", "{path}");
        if path != "/own" {
            assert_eq!(answer.header("x-frame-options"), "DENY", "{path}");
            assert_eq!(answer.header("content-security-policy"), "frame-ancestors 'none'", "{path}");
        }
    }
    assert_eq!(client.get("/").send().await.header("cache-control"), "");
    assert_eq!(client.get("/cookie").send().await.header("cache-control"), "no-store");
    for name in ["Cookie", "Authorization"] {
        assert_eq!(client.get("/").header(name, "x").send().await.header("cache-control"), "no-store", "{name}");
        // The handler has the last word, once.
        let answer = client.get("/own").header(name, "x").send().await;
        for (header, value) in own {
            let all: Vec<_> = answer.headers().get_all(header).iter().collect();
            assert_eq!(all, [value], "{header}");
        }
    }
}

/// What would protect nothing stops the start, and does not wait to be noticed.
#[test]
fn middleware_that_sees_nothing_panics_at_the_start() {
    let nothing = async || ();
    let cors = tower_http::cors::CorsLayer::new;
    let message = |make: &(dyn Fn() + std::panic::RefUnwindSafe)| {
        let panic = std::panic::catch_unwind(make).expect_err("it should not start");
        let text = panic.downcast_ref::<String>().cloned();
        text.or_else(|| panic.downcast_ref::<&str>().map(|it| it.to_string())).unwrap()
    };
    let too_early = "`route_layer` comes before any route";
    let text = message(&|| drop(Router::<()>::new().route_layer(cors()).route("/", get(nothing))));
    assert!(text.contains(too_early), "{text}");
    let text = message(&|| {
        let inner = Router::<()>::new().route_layer(cors()).route("/", get(nothing));
        drop(Router::new().route("/a", get(nothing)).nest("/admin", inner));
    });
    assert!(text.contains(too_early), "{text}");
    for merged in [true, false] {
        let text = message(&|| {
            let (outer, inner) = (Router::<()>::new().route("/a", get(nothing)), Router::new().layer(cors()));
            drop(if merged { outer.merge(inner) } else { outer.nest("/b", inner) });
        });
        assert!(text.contains("middleware and no routes"), "{text}");
    }
    let inner = || Router::<()>::new().route("/", get(nothing));
    let text = message(&|| drop(Router::new().nest("/a", inner().on_error(|it| it.status()))));
    assert!(text.contains("`on_error`"), "{text}");
    let text = message(&|| drop(Router::new().nest("/a", inner().before_body(async |_, _| Ok(())))));
    assert!(text.contains("`before_body`"), "{text}");
    // These do something.
    drop(Router::<()>::new().layer(cors()).route("/", get(nothing)).with_state(()));
    drop(Router::new().nest("/a", Router::<()>::new().layer(cors()).route("/", get(nothing))).with_state(()));
    drop(Router::<()>::new().merge(Router::new().ready_check(async |()| Ok::<_, BoxError>(()))).with_state(()));
}

#[tokio::test]
async fn health_and_readiness() {
    let up = Arc::new(Mutex::new(true));
    let check = async |up: Arc<Mutex<bool>>| if *up.lock().unwrap() { Ok(()) } else { Err("hunter2") };
    let router = Router::new().ready_check(check);
    let checked = client(router, up.clone());
    assert_eq!(checked.get("/health").send().await.text(), r#"{"status":"ok"}"#);
    assert_eq!(checked.get("/ready").send().await.text(), r#"{"status":"ok"}"#);
    *up.lock().unwrap() = false;
    // All who ask within a second get the same answer.
    assert_eq!(checked.get("/ready").send().await.status(), 200);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let response = checked.get("/ready").send().await;
    assert_eq!((response.status().as_u16(), response.text()), (503, r#"{"status":"unavailable"}"#));
    assert_eq!(checked.get("/health").send().await.status(), 200);

    // However many ask, it checks once a second.
    let count = Arc::new(AtomicUsize::new(0));
    let slow = async |count: Arc<AtomicUsize>| {
        count.fetch_add(1, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(50)).await;
        Ok::<_, BoxError>(())
    };
    let checked = client(Router::new().ready_check(slow), count.clone());
    let begin = Instant::now();
    for _ in 0..100 {
        assert_eq!(checked.get("/ready").send().await.status(), 200);
    }
    let most = 1 + begin.elapsed().as_secs() as usize;
    assert!((1..=most).contains(&count.load(Ordering::Relaxed)), "{count:?} {most}");

    let own = client(Router::new().route("/health", get(async || "mine")), ());
    assert_eq!(own.get("/health").send().await.text(), "mine");
}

/// A `tower` middleware that counts, written by hand.
#[derive(Clone)]
struct Counted<T>(T, Arc<AtomicUsize>);

impl<T: tower_service::Service<Request>> tower_service::Service<Request> for Counted<T> {
    type Response = T::Response;
    type Error = T::Error;
    type Future = T::Future;

    fn poll_ready(&mut self, cx: &mut std::task::Context<'_>) -> std::task::Poll<Result<(), T::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, request: Request) -> T::Future {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.0.call(request)
    }
}

struct Count(Arc<AtomicUsize>);

impl<T> tower_layer::Layer<T> for Count {
    type Service = Counted<T>;

    fn layer(&self, inner: T) -> Counted<T> {
        Counted(inner, self.0.clone())
    }
}

#[tokio::test]
async fn middleware() {
    use tower_http::compression::CompressionLayer;
    use tower_http::cors::{Any, CorsLayer};
    use tower_http::decompression::RequestDecompressionLayer;

    let (all, some) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let long = "Ironwire ".repeat(200);
    let counted = Router::new().route("/counted", get(async || "a")).layer(Count(some.clone()));
    let router = Router::new()
        .route("/long", get(async || "Ironwire ".repeat(200)))
        .route("/length", post(async |body: Bytes| body.len().to_string()))
        .route_layer(RequestDecompressionLayer::new())
        .merge(counted)
        .layer(CompressionLayer::new())
        .layer(CorsLayer::new().allow_origin(Any).allow_methods([Method::PUT]))
        .layer(Count(all.clone()));
    let config = Config { max_body: 10_000, access_log: false, ..Config::default() };
    let client = TestClient::with_config(router.with_state(()), config);

    assert_eq!(client.get("/counted").send().await.text(), "a");
    let plain = client.get("/long").send().await;
    assert_eq!(plain.text(), long);
    assert_eq!(client.get("/none").send().await.status(), 404);
    assert_eq!((all.load(Ordering::SeqCst), some.load(Ordering::SeqCst)), (3, 1));

    // A body of unknown length, from a middleware of tower-http.
    let packed = client.get("/long").header("Accept-Encoding", "gzip").send().await;
    assert_eq!((packed.header("content-encoding"), packed.header("transfer-encoding")), ("gzip", "chunked"));
    assert!(packed.body().len() < 200 && packed.body().starts_with(&[0x1f, 0x8b]));
    // And back, for a request.
    let request = client.post("/length").header("Content-Encoding", "gzip").body(packed.body());
    assert_eq!(request.send().await.text(), long.len().to_string());
    // What it unpacks to has the limit of a body.
    let config = Config { max_body: 1_000, access_log: false, ..Config::default() };
    let router = Router::new().route("/length", post(async |body: Bytes| body.len().to_string()));
    let app = router.route_layer(RequestDecompressionLayer::new()).with_state(());
    let small = TestClient::with_config(app, config);
    let request = small.post("/length").header("Content-Encoding", "gzip").body(packed.body());
    assert_eq!(request.send().await.status(), 413);

    let preflight = client.request("OPTIONS", "/long").header("Origin", "http://a");
    let preflight = preflight.header("Access-Control-Request-Method", "PUT").send().await;
    assert_eq!((preflight.status().as_u16(), preflight.header("access-control-allow-methods")), (200, "PUT"));
}

/// A body that gives `parts`, each after the runtime had something else to do.
fn stream(parts: Vec<Result<&'static str, std::io::Error>>) -> Body {
    struct Parts(std::vec::IntoIter<Result<&'static str, std::io::Error>>, bool);
    impl http_body::Body for Parts {
        type Data = Bytes;
        type Error = std::io::Error;
        fn poll_frame(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, std::io::Error>>> {
            self.1 = !self.1;
            if self.1 {
                cx.waker().wake_by_ref();
                return std::task::Poll::Pending;
            }
            let part = self.0.next();
            std::task::Poll::Ready(part.map(|it| it.map(|it| http_body::Frame::data(Bytes::from(it)))))
        }
    }
    Body::new(Parts(parts.into_iter(), false))
}

#[tokio::test]
async fn streamed_bodies() {
    let router = Router::new()
        .route("/good", get(async || stream(vec![Ok("ab"), Ok(""), Ok("cde")])))
        .route("/bad", get(async || stream(vec![Ok("ab"), Err(std::io::Error::other("hunter2"))])));
    let client = client(router, ());
    let response = client.get("/good").send().await;
    assert_eq!((response.text(), response.header("transfer-encoding")), ("abcde", "chunked"));
    // HTTP/1.0 has no chunks: the connection ends the body.
    let answer = client.raw(b"GET /good HTTP/1.0\r\nConnection: keep-alive\r\n\r\nGET /good HTTP/1.0\r\n\r\n").await;
    let answer = String::from_utf8(answer).unwrap();
    assert!(answer.ends_with("connection: close\r\n\r\nabcde"), "{answer}");
    assert!(!answer.contains("chunked"));
    // A client can tell that a body is cut: the last chunk is missing.
    let answer = client.raw(b"GET /bad HTTP/1.1\r\nHost: a\r\n\r\n").await;
    assert!(answer.ends_with(b"\r\n\r\n2\r\nab\r\n"), "{}", String::from_utf8_lossy(&answer));
}

/// What `main` prints when it returns the error.
#[tokio::test]
async fn errors_at_the_start_say_what_to_change() {
    let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = taken.local_addr().unwrap();
    let config = Config { address, ..Config::default() };
    let error = Server::new(Router::new().with_state(()), config).run().await.unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
    assert!(error.to_string().starts_with(&format!("cannot listen on {address}, which HOST and PORT say: ")), "{error}");

    let error = AppError::conflict("There is one.").with_cause("the second try");
    assert_eq!(BoxError::from(error).to_string(), "409 Conflict: There is one.: the second try");
    assert_eq!(BoxError::from(AppError::not_found()).to_string(), "404 Not Found");
}
