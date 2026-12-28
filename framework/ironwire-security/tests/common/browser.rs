//! What a browser does in a sign-in.

#![allow(dead_code)]

use crate::common::{CLIENT, Provider, SECRET};
use cookie::Cookie;
use ironwire_security::{Auth, AuthUser, MemoryStore, Oidc, OidcConfig, SessionStore};
use ironwire_test::{TestClient, TestResponse};
use ironwire_web::{Config, HeaderMap, Method, Router, get, post};
use std::collections::BTreeMap;
use std::time::Duration;

pub const ORIGIN: &str = "https://app.example";

pub fn config(provider: &Provider) -> OidcConfig {
    let redirect = format!("{ORIGIN}/callback");
    let new = OidcConfig::new(&provider.url, CLIENT, Some(SECRET.to_string()), redirect);
    OidcConfig { roles_claim: "realm_access.roles".to_string(), ..new }
}

pub async fn application(config: OidcConfig) -> TestClient {
    application_with(config, MemoryStore::default()).await
}

pub async fn application_with(config: OidcConfig, store: impl SessionStore) -> TestClient {
    application_within(config, store, Duration::from_secs(30)).await
}

/// With this time limit for a handler.
pub async fn application_within(config: OidcConfig, store: impl SessionStore, limit: Duration) -> TestClient {
    application_of(Oidc::discover(config, store).await.unwrap(), limit)
}

pub fn application_of(oidc: Oidc, limit: Duration) -> TestClient {
    let tokens = oidc.clone();
    let (auth, sessions) = (Auth::new().with_sessions(oidc.sessions()), oidc.sessions());
    let admin = Router::new()
        .route("/", get(async || "admin").post(async || "changed"))
        .route_layer(auth.require_role("ADMIN"));
    let app = Router::new()
        .route("/me", get(async |user: AuthUser| user.subject().to_string()))
        .route("/email", get(async |user: AuthUser| user.claim::<String>("email").unwrap_or_default()))
        .route(
            "/token",
            {
                let token = move |method: Method, headers: HeaderMap| {
                    let oidc = tokens.clone();
                    async move { oidc.access_token(&method, &headers).await.map(|it| it.secret().to_string()) }
                };
                get(token.clone()).post(token)
            },
        )
        .route("/change", post(async |_: AuthUser| "changed"))
        .route(
            "/everywhere",
            post(move |user: AuthUser| {
                let sessions = sessions.clone();
                async move { sessions.end_all(user.issuer(), user.subject()).await.map(|it| it.to_string()) }
            }),
        )
        .nest("/admin", admin)
        .merge(oidc.routes())
        .with_state(auth);
    let config = Config { request_timeout: limit, access_log: false, ..Config::default() };
    TestClient::with_config(app, config)
}

#[derive(Clone)]
pub struct Browser {
    pub app: TestClient,
    pub cookies: BTreeMap<String, String>,
}

impl Browser {
    pub fn new(app: &TestClient) -> Browser {
        Browser { app: app.clone(), cookies: BTreeMap::new() }
    }

    /// Keeps the cookies of a response, and checks how each of them is set.
    fn keep(&mut self, response: &TestResponse) {
        for line in response.headers().get_all("set-cookie") {
            let line = line.to_str().unwrap();
            let cookie = Cookie::parse(line.to_string()).unwrap();
            assert!(cookie.name().starts_with("__Host-"), "{line}");
            assert_eq!(cookie.http_only(), Some(true), "{line}");
            assert_eq!(cookie.secure(), Some(true), "{line}");
            assert_eq!(cookie.same_site(), Some(cookie::SameSite::Lax), "{line}");
            assert_eq!((cookie.path(), cookie.domain()), (Some("/"), None), "{line}");
            if cookie.max_age().unwrap().is_zero() {
                self.cookies.remove(cookie.name());
            } else {
                assert!(cookie.value().len() >= 43, "{line}");
                self.cookies.insert(cookie.name().to_string(), cookie.value().to_string());
            }
        }
    }

    pub async fn send(&mut self, method: &str, target: &str, headers: &[(&str, &str)]) -> TestResponse {
        let mut request = self.app.request(method, target);
        if !self.cookies.is_empty() {
            let all: Vec<String> = self.cookies.iter().map(|(name, value)| format!("{name}={value}")).collect();
            request = request.header("Cookie", &all.join("; "));
        }
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let response = request.send().await;
        self.keep(&response);
        response
    }

    pub async fn get(&mut self, target: &str) -> TestResponse {
        self.send("GET", target, &[]).await
    }

    /// Starts to sign in, and returns the URL at the provider.
    pub async fn login(&mut self, target: &str) -> String {
        let response = self.get(target).await;
        assert_eq!(response.status(), 303);
        assert_eq!(response.header("cache-control"), "no-store");
        response.header("location").to_string()
    }

    /// Goes to the provider, which sends the browser back to this path.
    pub async fn authorize(&self, url: &str) -> String {
        let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        let response = http.get(url).send().await.unwrap();
        assert_eq!(response.status().as_u16(), 302);
        let to = response.headers()["location"].to_str().unwrap();
        to.strip_prefix(ORIGIN).unwrap().to_string()
    }

    /// Signs in as far as the last step, whose response it returns.
    pub async fn sign_in(&mut self) -> TestResponse {
        self.sign_in_at("/login").await
    }

    pub async fn sign_in_at(&mut self, path: &str) -> TestResponse {
        let url = self.login(path).await;
        let back = self.authorize(&url).await;
        self.get(&back).await
    }
}

/// Where the page that answers a sign-out goes on to. Its link and what it does by itself have to be the same.
pub fn signs_out_at(response: &TestResponse) -> String {
    assert_eq!((response.status().as_u16(), response.header("content-type")), (200, "text/html; charset=utf-8"));
    let between = |before: &str| response.text().split_once(before).unwrap().1.split_once('"').unwrap().0.to_string();
    let to = between("content=\"0;url=");
    assert_eq!(between("href=\""), to);
    to.replace("&#39;", "'").replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}
