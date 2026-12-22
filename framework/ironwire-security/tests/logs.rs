//! Nothing secret is in the logs, with everything logged that any crate has to
//! say. Alone in its program, since the log is one for all of it.

mod common;
#[path = "common/browser.rs"]
mod browser;

use browser::{Browser, application, config};
use common::{AUDIENCE, CLIENT, Key, Provider, SECRET, now};
use ironwire_security::{Auth, AuthUser, ClientCredentials, CredentialsConfig, JwtConfig, JwtVerifier};
use ironwire_test::TestClient;
use ironwire_web::{Router, get};
use serde_json::json;
use std::io::Write;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn no_secret_is_logged() {
    let log = Log::default();
    let writer = log.clone();
    tracing_subscriber::fmt().with_env_filter("trace").with_ansi(false).with_writer(move || writer.clone()).init();

    let provider = Provider::start().await;
    let mut secrets = Vec::new();

    // Good and bad access tokens.
    let verifier = JwtVerifier::new(JwtConfig::new(&provider.url, AUDIENCE, provider.jwks_url())).unwrap();
    let auth = Auth::new().with_jwt(verifier);
    let app = Router::new().route("/", get(async |user: AuthUser| format!("{user:?}"))).with_state(auth);
    let api = TestClient::with_config(app, ironwire_web::Config::default());
    let mut expired = provider.claims();
    expired["exp"] = json!(now() - 100);
    let tokens = [
        (provider.key().token("RS256", &provider.claims()), 200),
        (provider.key().token("RS256", &expired), 401),
        (Key::rsa("first").token("RS256", &provider.claims()), 401),
        (Key::rsa("unknown").token("RS256", &provider.claims()), 401),
        ("not-a-token-but-perhaps-a-password".to_string(), 401),
    ];
    for (token, status) in tokens {
        let response = api.get("/").header("Authorization", &format!("Bearer {token}")).send().await;
        assert_eq!(response.status(), status);
        secrets.extend(token.split('.').skip(1).map(str::to_string));
        secrets.push(token);
    }

    // A sign-in that works, some that do not, and a sign-out.
    let app = application(config(&provider)).await;
    let mut browser = Browser::new(&app);
    assert_eq!(browser.sign_in().await.status(), 303);
    secrets.extend(browser.cookies.values().cloned());
    assert_eq!(browser.get("/me").await.status(), 200);
    assert_eq!(browser.send("POST", "/logout", &[]).await.status(), 303);
    provider.change(|it| it.change_claims = Some(Box::new(|it| it["nonce"] = json!("wrong-nonce-of-the-provider"))));
    assert_eq!(Browser::new(&app).sign_in().await.status(), 401);
    provider.change(|it| it.change_claims = Some(Box::new(|it| it["exp"] = json!("wrong-type-of-the-provider"))));
    assert_eq!(Browser::new(&app).sign_in().await.status(), 401);
    provider.change(|it| it.change_claims = None);
    let mut browser = Browser::new(&app);
    browser.login("/login").await;
    secrets.extend(browser.cookies.values().cloned());
    assert_eq!(browser.get("/callback?code=a-code-from-elsewhere&state=a-state-from-elsewhere").await.status(), 400);
    secrets.extend(["a-code-from-elsewhere", "a-state-from-elsewhere", "-of-the-provider"].map(String::from));

    // What the provider says about a sign-out, good and bad.
    let mut claims = provider.claims();
    claims["aud"] = json!(CLIENT);
    let bad = provider.key().token("RS256", &claims);
    claims["jti"] = json!("the-id-of-a-logout-token");
    claims["events"] = json!({"http://schemas.openid.net/event/backchannel-logout": {}});
    for (token, status) in [(bad, 400), (provider.key().token("RS256", &claims), 200)] {
        let response = app.post("/backchannel-logout").body(format!("logout_token={token}")).send().await;
        assert_eq!(response.status(), status);
        secrets.extend(token.split('.').skip(1).map(str::to_string));
    }

    // Client credentials, good and bad.
    let mut credentials = CredentialsConfig {
        token_url: format!("{}/token", provider.url),
        client_id: CLIENT.to_string(),
        client_secret: SECRET.to_string(),
        scopes: vec!["items".to_string()],
        audience: None,
    };
    let token = ClientCredentials::new(credentials.clone()).unwrap().token().await.unwrap();
    tracing::info!(?token, header = ?token.header().unwrap(), ?credentials, "what a careless handler logs");
    secrets.push(token.secret().to_string());
    credentials.client_secret = "another-secret-that-is-wrong".to_string();
    secrets.push(credentials.client_secret.clone());
    let error = ClientCredentials::new(credentials).unwrap().token().await.unwrap_err();
    assert_eq!(error.status(), 503);
    tracing::error!(?error, "what a careless handler logs");

    secrets.extend(provider.behaviour.lock().unwrap().secrets.clone());
    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    // It did log, and with the reasons.
    for line in ["TRACE", "the token has expired", "the signature of the token is wrong", "signed in", "careless", "signed out by"] {
        assert!(log.contains(line), "{line:?} is not in the log");
    }
    assert!(secrets.len() > 30);
    for secret in secrets.iter().filter(|it| !it.is_empty()) {
        if let Some(at) = log.find(secret.as_str()) {
            let start = log[..at].rfind('\n').map_or(0, |it| it + 1);
            let end = log[at..].find('\n').map_or(log.len(), |it| at + it);
            panic!("{secret:?} is in the log: {}", &log[start..end]);
        }
    }
}
