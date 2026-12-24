//! Users for the tests of an application, without an identity provider.

use crate::{Algorithm, Auth, JwtConfig, JwtVerifier};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ironwire_web::{Config, Json, Router, Server, get};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

const KEY: &str = "test";

/// An issuer of access tokens on 127.0.0.1, with a key of its own. It ends when it is dropped.
///
/// ```no_run
/// # async fn test() {
/// use ironwire_security::testing::TestIssuer;
///
/// let issuer = TestIssuer::start().await;
/// let auth = issuer.auth();                      // for the state of the application
/// let ada = issuer.bearer("ada", &["ADMIN"]);    // client.get("/me").header("Authorization", &ada)
/// # }
/// ```
pub struct TestIssuer {
    pair: EcdsaKeyPair,
    config: JwtConfig,
    server: JoinHandle<()>,
}

impl TestIssuer {
    /// # Panics
    ///
    /// If it cannot listen.
    pub async fn start() -> TestIssuer {
        let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).expect("cannot make a key");
        // 4, x, y.
        let public = pair.public_key().as_ref();
        let (x, y) = (base64(&public[1..33]), base64(&public[33..65]));
        let keys = json!({ "keys": [{ "kty": "EC", "crv": "P-256", "kid": KEY, "use": "sig", "x": x, "y": y }] });
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("cannot listen");
        let url = format!("http://{}", listener.local_addr().expect("a listener without an address"));
        let app = Router::new().route("/keys", get(async |ironwire_web::State(it): ironwire_web::State<Value>| Json(it)));
        let server = Server::new(app.with_state(keys), Config { access_log: false, ..Config::default() });
        let server = tokio::spawn(server.serve(listener, std::future::pending()));
        let config = JwtConfig { algorithms: vec![Algorithm::ES256], ..JwtConfig::new(&url, "test", format!("{url}/keys")) };
        TestIssuer { pair, config, server }
    }

    /// The settings that let its tokens in, for a `JwtVerifier`.
    pub fn config(&self) -> JwtConfig {
        self.config.clone()
    }

    /// An `Auth` that lets its tokens in, and nothing else.
    pub fn auth(&self) -> Auth {
        Auth::new().with_jwt(JwtVerifier::new(self.config()).expect("the settings of a test are good"))
    }

    /// The value of `Authorization` for this user, good for an hour.
    pub fn bearer(&self, subject: &str, roles: &[&str]) -> String {
        format!("Bearer {}", self.token(json!({ "sub": subject, "roles": roles })))
    }

    /// A signed token with these claims. `iss`, `aud`, `iat` and `exp` are the right ones unless they
    /// are given: with an `exp` that is over, or another `aud`, it is one that has to be refused.
    pub fn token(&self, claims: Value) -> String {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |it| it.as_secs());
        let mut all = json!({ "iss": self.config.issuer, "aud": "test", "iat": now, "exp": now + 3600 });
        for (name, value) in claims.as_object().expect("claims are an object") {
            all[name] = value.clone();
        }
        let head = json!({ "typ": "JWT", "alg": "ES256", "kid": KEY });
        let message = format!("{}.{}", base64(head.to_string()), base64(all.to_string()));
        let signature = self.pair.sign(&SystemRandom::new(), message.as_bytes()).expect("cannot sign");
        format!("{message}.{}", base64(signature))
    }
}

impl Drop for TestIssuer {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn base64(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}
