//! The whole sign-in against a real provider. `scripts/test-keycloak.sh` starts
//! it and sets the variables.

use ironwire_security::{
    Auth, AuthUser, ClientCredentials, CredentialsConfig, IntrospectionConfig, Introspector, JwtConfig, JwtVerifier,
    MemoryStore, Oidc, OidcConfig,
};
use ironwire_web::{Config, HeaderMap, Method, Router, Server, get};
use reqwest::{Response, Url};
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;
use tokio::net::TcpListener;

/// Keycloak knows it: `scripts/keycloak.sh`.
const APP: &str = "http://127.0.0.1:18091";

fn variable(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set: use scripts/test-keycloak.sh"))
}

/// Follows no redirect by itself, and keeps the cookies of each site.
struct Browser {
    http: reqwest::Client,
    cookies: HashMap<(u16, String), String>,
}

impl Browser {
    fn new() -> Browser {
        let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        Browser { http, cookies: HashMap::new() }
    }

    async fn send(&mut self, method: Method, url: &str, form: Option<&[(&str, &str)]>) -> Response {
        let url = Url::parse(url).unwrap();
        let (port, origin) = (url.port().unwrap(), url.origin().ascii_serialization());
        let mine = self.cookies.iter().filter(|it| it.0.0 == port);
        let cookies: Vec<String> = mine.map(|((_, name), value)| format!("{name}={value}")).collect();
        let mut request = self.http.request(method, url).header("cookie", cookies.join("; "));
        if let Some(form) = form {
            let mut body = Url::parse("http://a").unwrap();
            body.query_pairs_mut().extend_pairs(form);
            request = request.header("content-type", "application/x-www-form-urlencoded");
            request = request.header("origin", origin).body(body.query().unwrap().to_string());
        }
        let response = request.send().await.unwrap();
        for line in response.headers().get_all("set-cookie") {
            let cookie = cookie::Cookie::parse(line.to_str().unwrap().to_string()).unwrap();
            let key = (port, cookie.name().to_string());
            match cookie.max_age().is_some_and(|it| it.is_zero()) || cookie.value().is_empty() {
                true => drop(self.cookies.remove(&key)),
                false => drop(self.cookies.insert(key, cookie.value().to_string())),
            }
        }
        response
    }

    async fn get(&mut self, url: &str) -> Response {
        self.send(Method::GET, url, None).await
    }

    /// The status and the text of a page of the application.
    async fn read(&mut self, path: &str) -> (u16, String) {
        let response = self.get(&format!("{APP}{path}")).await;
        (response.status().as_u16(), response.text().await.unwrap())
    }

    /// Fills in the form of Keycloak.
    async fn sign_in(&mut self) {
        let start = self.get(&format!("{APP}/login")).await;
        let page = self.get(location(&start)).await;
        assert_eq!(page.status().as_u16(), 200);
        let page = page.text().await.unwrap();
        let action = page.split("action=\"").nth(1).expect("a form").split('"').next().unwrap().replace("&amp;", "&");
        let password = variable("KEYCLOAK_USER_PASSWORD");
        let answer = self.send(Method::POST, &action, Some(&[("username", "ada"), ("password", &password)])).await;
        assert_eq!(answer.status().as_u16(), 302, "Keycloak does not take the password");
        let back = location(&answer);
        assert!(back.starts_with(&format!("{APP}/callback?")) && back.contains("&iss="), "{back}");
        let done = self.get(back).await;
        assert_eq!((done.status().as_u16(), location(&done)), (303, "/"));
    }
}

fn location(response: &Response) -> &str {
    response.headers()["location"].to_str().unwrap()
}

async fn wait_for(browser: &mut Browser, path: &str, status: u16) {
    for _ in 0..50 {
        if browser.read(path).await.0 == status {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{path} is not {status}");
}

#[tokio::test]
#[ignore = "needs Keycloak"]
async fn a_real_provider() {
    let keycloak = variable("KEYCLOAK_URL");
    let (issuer, secret) = (format!("{keycloak}/realms/ironwire"), variable("KEYCLOAK_CLIENT_SECRET"));
    let endpoint = |name: &str| format!("{issuer}/protocol/openid-connect/{name}");
    let config = OidcConfig {
        logout_url: Some(format!("{APP}/bye")),
        keep_tokens: true,
        roles_claim: "realm_access.roles".to_string(),
        ..OidcConfig::new(&issuer, "items-web", Some(secret.clone()), format!("{APP}/callback"))
    };
    let oidc = Oidc::discover(config, MemoryStore::default()).await.unwrap();
    let jwt = JwtConfig {
        roles_claim: "realm_access.roles".to_string(),
        ..JwtConfig::new(&issuer, "items-api", endpoint("certs"))
    };
    // Keycloak only tells a client about tokens that are for it.
    let asking = IntrospectionConfig {
        roles_claim: "realm_access.roles".to_string(),
        keep_for: Duration::ZERO,
        ..IntrospectionConfig::new(endpoint("token/introspect"), "items-api", &secret, &issuer, "items-api")
    };
    let (web, api, asked) = (
        Auth::new().with_sessions(oidc.sessions()),
        Auth::new().with_jwt(JwtVerifier::new(jwt).unwrap()),
        Auth::new().with_introspection(Introspector::new(asking).unwrap()),
    );
    let checked = |auth: &Auth| {
        let route = Router::new().route("/", get(async || "in"));
        route.route_layer(auth.require_scope("email")).route_layer(auth.require_role("ADMIN"))
    };
    let tokens = oidc.clone();
    let token = move |method: Method, headers: HeaderMap| {
        let oidc = tokens.clone();
        async move { oidc.access_token(&method, &headers).await.map(|it| it.secret().to_string()) }
    };
    let app = Router::new()
        .route("/me", get(async |user: AuthUser| user.claim::<String>("email").unwrap_or_default()))
        .route("/token", get(token))
        .nest("/admin", Router::new().route("/", get(async || "in")).route_layer(web.require_role("ADMIN")))
        .nest("/api", checked(&api))
        .nest("/asked", checked(&asked))
        .merge(oidc.routes())
        .with_state(web);
    let listener = TcpListener::bind(APP.strip_prefix("http://").unwrap()).await.unwrap();
    let server = Server::new(app, Config { access_log: false, ..Config::default() });
    tokio::spawn(server.serve(listener, std::future::pending()));

    // Sign-in, with the claims and the roles of the ID token.
    let mut browser = Browser::new();
    assert_eq!(browser.read("/me").await.0, 401);
    browser.sign_in().await;
    assert_eq!(browser.read("/me").await, (200, "ada@example.com".to_string()));
    assert_eq!(browser.read("/admin").await.0, 200);

    // The access token of the user, checked here and by Keycloak.
    let call = async |path: &str, token: &str| {
        let request = reqwest::Client::new().get(format!("{APP}{path}")).bearer_auth(token);
        request.send().await.unwrap().status().as_u16()
    };
    let (status, first) = browser.read("/token").await;
    assert_eq!(status, 200);
    assert_eq!((call("/api", &first).await, call("/asked", &first).await), (200, 200));
    assert_eq!((call("/api", "a.b.c").await, call("/asked", "a.b.c").await), (401, 401));

    // It lasts 6 seconds, and each refresh token works once.
    let mut last = first.clone();
    for _ in 0..2 {
        tokio::time::sleep(Duration::from_millis(5100)).await;
        let (status, next) = browser.read("/token").await;
        assert_eq!((status, next == last), (200, false));
        assert_eq!((call("/api", &next).await, call("/asked", &next).await), (200, 200));
        last = next;
    }
    assert_eq!(call("/asked", &first).await, 401);

    // The application by itself. This user has no role.
    let credentials = CredentialsConfig {
        token_url: endpoint("token"),
        client_id: "items-web".to_string(),
        client_secret: secret,
        scopes: vec!["email".to_string()],
        audience: None,
    };
    let own = ClientCredentials::new(credentials).unwrap().token().await.unwrap();
    assert_eq!((call("/api", own.secret()).await, call("/asked", own.secret()).await), (403, 403));

    // Signing out here also does so there: the next sign-in asks for the password.
    let bye = browser.send(Method::POST, &format!("{APP}/logout"), Some(&[])).await;
    assert_eq!(bye.status(), 200);
    let page = bye.text().await.unwrap();
    let to = page.split_once("href=\"").unwrap().1.split_once('"').unwrap().0.replace("&amp;", "&");
    assert!(to.starts_with(&endpoint("logout")), "{to}");
    let there = browser.get(&to).await;
    assert_eq!((there.status().as_u16(), location(&there)), (302, &*format!("{APP}/bye")));
    assert_eq!(browser.read("/me").await.0, 401);
    browser.sign_in().await;

    // An administrator ends all sessions, and Keycloak says so.
    assert_eq!(browser.read("/me").await.0, 200);
    let form = [
        ("grant_type", "password"),
        ("client_id", "admin-cli"),
        ("username", "admin"),
        ("password", &variable("KEYCLOAK_ADMIN_PASSWORD")),
    ];
    let url = format!("{keycloak}/realms/master/protocol/openid-connect/token");
    let admin = Browser::new().send(Method::POST, &url, Some(&form)).await.text().await.unwrap();
    let admin: Value = serde_json::from_str(&admin).unwrap();
    assert!(admin["access_token"].is_string(), "the administrator cannot sign in: {}", admin["error"]);
    let ask = |method: Method, path: &str| {
        let request = reqwest::Client::new().request(method, format!("{keycloak}/admin/realms/ironwire/{path}"));
        request.bearer_auth(admin["access_token"].as_str().unwrap()).send()
    };
    let users = ask(Method::GET, "users?username=ada").await.unwrap().text().await.unwrap();
    let users: Value = serde_json::from_str(&users).unwrap();
    let path = format!("users/{}/logout", users[0]["id"].as_str().unwrap());
    assert_eq!(ask(Method::POST, &path).await.unwrap().status().as_u16(), 204);
    wait_for(&mut browser, "/me", 401).await;
    // And the same browser can sign in again.
    browser.sign_in().await;
    assert_eq!(browser.read("/me").await.0, 200);
}
