//! The middleware, with addresses, users and names.

use ironwire_limits::{Rate, RateLimit};
use ironwire_security::AuthUser;
use ironwire_security::testing::TestIssuer;
use ironwire_test::{TestClient, TestRequest};
use ironwire_web::{AppError, Router, State, get, measure};
use std::time::{Duration, Instant};

fn client(limit: &RateLimit) -> TestClient {
    let router = Router::new().route("/", get(async || "in")).route_layer(limit.clone());
    TestClient::new(router.with_state(()))
}

/// How many of `count` requests are let in. The others must be a 429 that says how long to wait.
async fn let_in(count: usize, request: impl Fn() -> TestRequest<'static>) -> usize {
    let mut done = 0;
    for _ in 0..count {
        let response = request().send().await;
        if response.status() == 200 {
            done += 1;
            continue;
        }
        assert_eq!(response.status(), 429);
        assert!((1..=3600).contains(&response.header("retry-after").parse().unwrap()));
        assert_eq!(response.header("content-type"), "application/problem+json");
        assert!(response.text().contains("too many requests"));
    }
    done
}

fn from(client: &TestClient, address: &str) -> &'static TestClient {
    Box::leak(Box::new(client.from_address(address.parse().unwrap())))
}

#[tokio::test]
async fn each_address_has_its_own() {
    let client = client(&RateLimit::new("api", Rate::per_hour(5)));
    let one = from(&client, "192.0.2.1:1000");
    assert_eq!(let_in(9, || one.get("/")).await, 5);
    let port = from(&client, "192.0.2.1:2000");
    assert_eq!(let_in(3, || port.get("/")).await, 0, "another connection is no other client");
    let mapped = from(&client, "[::ffff:192.0.2.1]:1000");
    assert_eq!(let_in(3, || mapped.get("/")).await, 0, "nor is another way to write it");
    let two = from(&client, "192.0.2.2:1000");
    assert_eq!(let_in(9, || two.get("/")).await, 5);
    // Somebody with one address of IPv6 has the whole network.
    let one = from(&client, "[2001:db8:0:1::1]:1");
    let same = from(&client, "[2001:db8:0:1:ffff::9]:1");
    let other = from(&client, "[2001:db8:0:2::1]:1");
    assert_eq!(let_in(3, || one.get("/")).await + let_in(9, || same.get("/")).await, 5);
    assert_eq!(let_in(9, || other.get("/")).await, 5);
}

#[tokio::test]
async fn nobody_is_somebody_else_by_a_header() {
    let client = client(&RateLimit::new("api", Rate::per_hour(5)));
    let one = from(&client, "192.0.2.1:1000");
    let mut done = 0;
    for number in 0..12 {
        let address = format!("198.51.100.{number}");
        let request = one.get("/").header("X-Forwarded-For", &address).header("X-Real-IP", &address);
        let request = request.header("Forwarded", &format!("for={address}"));
        done += usize::from(request.send().await.status() == 200);
    }
    assert_eq!(done, 5);
}

#[tokio::test]
async fn it_comes_back() {
    let client = client(&RateLimit::new("api", Rate::new(2, Duration::from_millis(1400))));
    let one = from(&client, "192.0.2.1:1000");
    assert_eq!(let_in(3, || one.get("/")).await, 2);
    let response = one.get("/").send().await;
    assert_eq!(response.header("retry-after"), "1");
    let start = Instant::now();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(one.get("/").send().await.status(), 200, "after what it was told to wait");
    // Not all at once, if the test was not held up.
    let again = one.get("/").send().await.status();
    assert!(again == 429 || start.elapsed() > Duration::from_millis(1300));
}

#[tokio::test]
async fn each_user_has_their_own() {
    let issuer = TestIssuer::start().await;
    let auth = issuer.auth();
    let limit = RateLimit::new("api", Rate::per_hour(5)).by_user(&auth);
    let router = Router::new().route("/", get(async |user: AuthUser| user.subject().to_string()));
    let client = TestClient::new(router.route_layer(limit).with_state(auth));
    let (ada, bob) = (issuer.bearer("ada", &[]), issuer.bearer("bob", &[]));
    let (one, two) = (from(&client, "192.0.2.1:1"), from(&client, "192.0.2.2:1"));
    assert_eq!(let_in(3, || one.get("/").header("Authorization", &ada)).await, 3);
    assert_eq!(let_in(9, || two.get("/").header("Authorization", &ada)).await, 2, "from anywhere");
    assert_eq!(let_in(9, || one.get("/").header("Authorization", &bob)).await, 5, "beside the first");
    // Nobody: whether they may is for the route to say, and they are counted by address.
    let mut answers = Vec::new();
    for number in 0..4 {
        let bad = format!("Bearer {number}{ada}");
        answers.push(one.get("/").send().await.status().as_u16());
        answers.push(one.get("/").header("Authorization", &bad).send().await.status().as_u16());
    }
    assert_eq!(answers, [401, 401, 401, 401, 401, 429, 429, 429]);
    assert_eq!(two.get("/").send().await.status(), 401);
}

#[tokio::test]
async fn by_a_name() {
    let limit = RateLimit::new("partners", Rate::per_hour(5)).by(|request| {
        // Only what is known is a name.
        let key = request.headers().get("x-api-key")?.to_str().ok()?;
        ["a", "b"].contains(&key).then(|| key.to_string())
    });
    let client = client(&limit);
    let one = from(&client, "192.0.2.1:1");
    assert_eq!(let_in(9, || one.get("/").header("X-Api-Key", "a")).await, 5);
    assert_eq!(let_in(9, || one.get("/").header("X-Api-Key", "b")).await, 5);
    assert_eq!(let_in(5, || one.get("/").header("X-Api-Key", "c")).await, 5);
    assert_eq!(let_in(5, || one.get("/").header("X-Api-Key", "d")).await, 0);
    // An address is no name, and a name no address.
    let limit = RateLimit::new("api", Rate::per_hour(1)).by(|request| {
        Some(request.headers().get("x-name")?.to_str().ok()?.to_string())
    });
    let client = self::client(&limit);
    let one = from(&client, "192.0.2.1:1");
    assert_eq!(let_in(2, || one.get("/").header("X-Name", "192.0.2.1")).await, 1);
    assert_eq!(let_in(2, || one.get("/")).await, 1);
}

#[tokio::test]
async fn a_handler_asks() {
    async fn sign_in(State(limit): State<RateLimit>, email: String) -> Result<&'static str, AppError> {
        limit.check(&email).await?;
        Ok("in")
    }
    let limit = RateLimit::new("sign-in", Rate::per_hour(3));
    let router = Router::new().route("/", ironwire_web::post(sign_in));
    let client: &'static TestClient = Box::leak(Box::new(TestClient::new(router.with_state(limit))));
    assert_eq!(let_in(9, || client.post("/").body("ada@example.org")).await, 3);
    assert_eq!(let_in(9, || client.post("/").body("bob@example.org")).await, 3);
    let counted = measure::read().into_iter().find(|it| {
        it.metric == &measure::LIMITED && it.labels == [("limit", "sign-in".into()), ("reason", "too_many".into())]
    });
    assert_eq!(counted.map(|it| it.value), Some(12.0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_at_once() {
    let limit = RateLimit::new("api", Rate::per_hour(500));
    let tasks: Vec<_> = (0..50)
        .map(|_| {
            let limit = limit.clone();
            tokio::spawn(async move {
                let mut done = 0;
                for _ in 0..100 {
                    done += u32::from(limit.check("one").await.is_ok());
                    tokio::task::yield_now().await;
                }
                done
            })
        })
        .collect();
    let mut done = 0;
    for task in tasks {
        done += task.await.unwrap();
    }
    assert_eq!(done, 500);
}
