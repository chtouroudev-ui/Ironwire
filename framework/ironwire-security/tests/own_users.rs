//! Sessions of users whom the application itself knows.

use ironwire_security::{Auth, AuthUser, MemoryStore, SessionConfig, Sessions};
use ironwire_test::{TestClient, TestResponse};
use ironwire_web::{AppError, FromRef, HeaderMap, Method, Response, Router, State, StatusCode, get, header, post};
use ironwire_web::IntoResponse;
use std::time::Duration;

#[derive(Clone)]
struct App(Sessions, Auth);

impl FromRef<App> for Auth {
    fn from_ref(app: &App) -> Auth {
        app.1.clone()
    }
}

async fn sign_in(State(app): State<App>, method: Method, headers: HeaderMap) -> Result<Response, AppError> {
    let user = AuthUser::new("here", "ada", vec!["admins".to_string()]);
    let cookie = app.0.begin(&method, &headers, user).await?;
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)], ()).into_response())
}

async fn sign_out(State(app): State<App>, method: Method, headers: HeaderMap) -> Result<Response, AppError> {
    let cookie = app.0.finish(&method, &headers).await?;
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)], ()).into_response())
}

fn client(config: &SessionConfig) -> (TestClient, Sessions) {
    let sessions = Sessions::new(MemoryStore::default(), config).unwrap();
    let auth = Auth::new().with_sessions(sessions.clone());
    let admin = Router::new().route("/", get(async || "admin")).route_layer(auth.require_role("admins"));
    let app = Router::new()
        .route("/sign-in", post(sign_in).get(sign_in))
        .route("/sign-out", post(sign_out).get(sign_out))
        .route("/me", get(async |user: AuthUser| user.subject().to_string()))
        .nest("/admin", admin)
        .with_state(App(sessions.clone(), auth));
    (TestClient::new(app), sessions)
}

/// What a browser sends back.
fn cookie(response: &TestResponse) -> String {
    response.header("set-cookie").split(';').next().unwrap().to_string()
}

async fn who(client: &TestClient, cookie: &str) -> StatusCode {
    client.get("/me").header("Cookie", cookie).send().await.status()
}

#[tokio::test]
async fn in_and_out() {
    let (client, sessions) = client(&SessionConfig::new("https://app.example/"));
    let first = client.post("/sign-in").send().await;
    assert_eq!(first.status(), 204);
    let text = first.header("set-cookie");
    for part in ["__Host-session=", "HttpOnly", "Secure", "SameSite=Lax", "Path=/"] {
        assert!(text.contains(part), "{text}");
    }
    let first = cookie(&first);
    let me = client.get("/me").header("Cookie", &first).send().await;
    assert_eq!((me.status().as_u16(), me.text()), (200, "ada"));
    assert_eq!(client.get("/admin").header("Cookie", &first).send().await.status(), 200);

    // Nobody can choose the session of somebody else before, and the old one ends.
    let second = cookie(&client.post("/sign-in").header("Cookie", &first).send().await);
    assert_ne!(first, second);
    assert_eq!((who(&client, &first).await, who(&client, &second).await), (StatusCode::UNAUTHORIZED, StatusCode::OK));

    let gone = client.post("/sign-out").header("Cookie", &second).send().await;
    assert!(gone.header("set-cookie").contains("Max-Age=0"));
    assert_eq!(who(&client, &second).await, 401);

    let third = cookie(&client.post("/sign-in").send().await);
    assert_eq!(sessions.end_all("here", "ada").await.unwrap(), 1);
    assert_eq!(who(&client, &third).await, 401);
}

#[tokio::test]
async fn not_from_another_site() {
    let (client, _) = client(&SessionConfig::new("https://app.example"));
    let from = async |method: &str, path: &str, name: &str, value: &str| {
        client.request(method, path).header(name, value).send().await
    };
    for path in ["/sign-in", "/sign-out"] {
        assert_eq!(from("POST", path, "Origin", "https://app.example").await.status(), 204);
        assert_eq!(from("POST", path, "Sec-Fetch-Site", "same-origin").await.status(), 204);
        for (name, value) in [("Origin", "https://evil.example"), ("Origin", "null"), ("Sec-Fetch-Site", "cross-site")] {
            let response = from("POST", path, name, value).await;
            assert_eq!((response.status().as_u16(), response.header("set-cookie")), (403, ""), "{path} {value}");
        }
        // A link is enough for a GET.
        let response = client.get(path).send().await;
        assert_eq!((response.status().as_u16(), response.header("set-cookie")), (500, ""));
    }
}

#[tokio::test]
async fn a_session_ends_by_itself() {
    let second = Duration::from_secs(1);
    let config = SessionConfig { lifetime: second, ..SessionConfig::new("https://app.example") };
    let (client, _) = client(&config);
    let it = cookie(&client.post("/sign-in").send().await);
    assert_eq!(who(&client, &it).await, 200);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(who(&client, &it).await, 401);
}

#[test]
fn settings() {
    let from = |set: &[(&str, &str)]| {
        SessionConfig::from_variables(|name| set.iter().find(|it| it.0 == name).map(|it| it.1.to_string()))
    };
    let config = from(&[("APP_URL", "https://app.example")]).unwrap();
    assert_eq!((config.lifetime.as_secs(), config.idle.unwrap().as_secs()), (8 * 3600, 3600));
    let config = from(&[("APP_URL", "https://a"), ("SESSION_SECONDS", "60"), ("SESSION_IDLE_SECONDS", "0")]).unwrap();
    assert_eq!((config.lifetime.as_secs(), config.idle), (60, None));
    assert!(from(&[]).is_err());
    for bad in ["app.example", "ftp://app.example", "data:text/html,x"] {
        assert!(Sessions::new(MemoryStore::default(), &SessionConfig::new(bad)).is_err(), "{bad}");
    }
    let never = SessionConfig { lifetime: Duration::ZERO, ..SessionConfig::new("https://app.example") };
    assert!(Sessions::new(MemoryStore::default(), &never).is_err());
}

#[tokio::test]
async fn a_user_knows_the_end() {
    use ironwire_security::testing::TestIssuer;
    use http::Extensions;
    use std::time::{SystemTime, UNIX_EPOCH};
    // That of the session, and not one that the user came with.
    let config = SessionConfig { lifetime: Duration::from_secs(1000), ..SessionConfig::new("https://app.example/") };
    let sessions = Sessions::new(MemoryStore::default(), &config).unwrap();
    let ada = AuthUser::new("here", "ada", vec![]).with_expires(Some(UNIX_EPOCH));
    let cookie = sessions.begin(&Method::POST, &HeaderMap::new(), ada).await.unwrap();
    let cookie = cookie.to_str().unwrap().split(';').next().unwrap().to_string();
    let headers = HeaderMap::from_iter([(header::COOKIE, cookie.parse().unwrap())]);
    let issuer = TestIssuer::start().await;
    let auth = issuer.auth().with_sessions(sessions);
    let user = auth.authenticate(&Method::GET, &headers, &Extensions::new()).await.unwrap();
    let left = user.expires().unwrap().duration_since(SystemTime::now()).unwrap();
    assert!((990..=1000).contains(&left.as_secs()), "{left:?}");
    // That of a token, with the leeway.
    let headers = HeaderMap::from_iter([(header::AUTHORIZATION, issuer.bearer("ada", &[]).parse().unwrap())]);
    let user = auth.authenticate(&Method::GET, &headers, &Extensions::new()).await.unwrap();
    let left = user.expires().unwrap().duration_since(SystemTime::now()).unwrap() - issuer.config().leeway;
    assert!((3590..=3600).contains(&left.as_secs()), "{left:?}");
}
