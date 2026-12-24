//! A sign-in in the browser with OpenID Connect (Keycloak, Google and others), with sessions.
//!
//! Needs: ironwire-web, ironwire-security, tokio.
//! Settings: OIDC_ISSUER, OIDC_CLIENT_ID, OIDC_CLIENT_SECRET, OIDC_REDIRECT_URL
//! (http://localhost:8080/callback on this machine), SESSION_KEYS (`openssl rand -hex 32`).
//! For several instances, or sessions that outlive a restart, `PostgresStore::new(db)` (feature
//! `postgres`) or `RedisStore::new(redis).await?` (feature `redis`) takes the place of `MemoryStore`.

use ironwire_security::{Auth, AuthUser, MemoryStore, Oidc, OidcConfig};
use ironwire_web::{App, AppError, BoxError, Config, Router, SafeHeaders, Server, get};

/// Somebody or nobody, without a 401.
async fn home(user: Result<AuthUser, AppError>) -> String {
    match user {
        Ok(user) => format!("Hello {}.", user.claim::<String>("name").unwrap_or_default()),
        Err(_) => "Go to /login?return_to=/ to sign in.".to_string(),
    }
}

/// `routes` has `/login`, the path of OIDC_REDIRECT_URL, `POST /logout` and more.
fn app(routes: Router<Auth>, auth: Auth) -> App {
    let members = Router::new().route("/", get(async || "only for members")).route_layer(auth.require_user());
    Router::new().route("/", get(home)).nest("/members", members).merge(routes).layer(SafeHeaders).with_state(auth)
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    let oidc = Oidc::discover(OidcConfig::from_env()?, MemoryStore::default()).await?;
    let auth = Auth::new().with_sessions(oidc.sessions());
    Server::new(app(oidc.routes(), auth), Config::from_env()?).run().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_test::TestClient;

    /// With a session: see the test in `tokens.rs`. With a real provider: `scripts/test-keycloak.sh`.
    #[tokio::test]
    async fn nobody_is_signed_in() {
        let client = TestClient::new(app(Router::new(), Auth::new()));
        assert!(client.get("/").send().await.text().contains("/login"));
        assert_eq!(client.get("/members").send().await.status(), 401);
    }
}
