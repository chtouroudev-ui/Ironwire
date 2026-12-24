//! An API for signed-in users: access tokens (JWT) of an identity provider such as Keycloak, roles.
//! (For a sign-in in the browser: `sign_in.rs`.)
//!
//! Needs: ironwire-web, ironwire-security, tokio; for the tests ironwire-test,
//! serde_json, and the feature `testing` of ironwire-security.
//! Settings: JWT_ISSUER, JWT_AUDIENCE, JWT_JWKS_URL; for Keycloak JWT_ROLES_CLAIM=realm_access.roles.

use ironwire_security::{Auth, AuthUser, JwtConfig, JwtVerifier};
use ironwire_web::{App, AppError, Config, FromRef, Path, Router, Server, State, delete, get, post};
use std::sync::Arc;

#[derive(Clone)]
struct Shop {
    auth: Auth,
    /// Who has ordered what.
    orders: Arc<Vec<(String, String)>>,
}

/// `AuthUser` as an argument finds the `Auth` in the state with this.
impl FromRef<Shop> for Auth {
    fn from_ref(shop: &Shop) -> Auth {
        shop.auth.clone()
    }
}

/// 401 if nobody is signed in. A user is known by the issuer and the subject, not by a name.
async fn my_orders(user: AuthUser, State(shop): State<Shop>) -> String {
    let mine = shop.orders.iter().filter(|it| it.0 == user.subject());
    mine.map(|it| it.1.as_str()).collect::<Vec<_>>().join(", ")
}

/// A rule that depends on the data is checked in the handler. Who may not see it gets a 404, which
/// does not say that it is there.
async fn order(user: AuthUser, State(shop): State<Shop>, Path(number): Path<usize>) -> Result<String, AppError> {
    let (owner, what) = shop.orders.get(number).ok_or_else(AppError::not_found)?;
    if owner != user.subject() && !user.has_role("ADMIN") {
        return Err(AppError::not_found());
    }
    Ok(what.clone())
}

fn app(shop: Shop) -> App {
    let admin = Router::new()
        .route("/orders", delete(async || "all gone"))
        // For the routes above it: 401 without a user, 403 without the role.
        .route_layer(shop.auth.require_role("ADMIN"));
    Router::new()
        .route("/orders", get(my_orders))
        .route("/orders/:number", get(order))
        // The same path for others: each `route_layer` is only around the methods of its own router.
        .merge(Router::new().route("/orders", post(async || "sent out")).route_layer(shop.auth.require_role("CLERK")))
        .nest("/admin", admin)
        .with_state(shop)
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    ironwire_web::init_logging();
    let auth = Auth::new().with_jwt(JwtVerifier::new(JwtConfig::from_env()?)?);
    Server::new(app(Shop { auth, orders: Arc::default() }), Config::from_env()?).run().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_security::testing::TestIssuer;
    use ironwire_security::{MemoryStore, SessionConfig, Sessions};
    use ironwire_test::TestClient;
    use ironwire_web::{HeaderMap, Method};

    /// With real tokens, of an issuer that only this test has.
    #[tokio::test]
    async fn tokens() {
        let issuer = TestIssuer::start().await;
        let client = TestClient::new(app(Shop { auth: issuer.auth(), orders: Arc::default() }));
        let post = async |token: &str| client.post("/orders").header("Authorization", token).send().await.status();
        assert_eq!(post(&issuer.bearer("eve", &["CLERK"])).await, 200);
        assert_eq!(post(&issuer.bearer("ada", &[])).await, 403);
        let over = issuer.token(serde_json::json!({ "sub": "eve", "roles": ["CLERK"], "exp": 1 }));
        assert_eq!(post(&format!("Bearer {over}")).await, 401);
        assert_eq!(client.get("/orders").header("Authorization", &issuer.bearer("ada", &[])).send().await.status(), 200);
    }

    /// Or without any issuer: it gives a user a session, and sends its cookie.
    async fn cookie(sessions: &Sessions, name: &str, roles: &[&str]) -> String {
        let user = AuthUser::new("test", name, roles.iter().map(|it| it.to_string()).collect());
        let cookie = sessions.begin(&Method::POST, &HeaderMap::new(), user).await.unwrap();
        cookie.to_str().unwrap().split(';').next().unwrap().to_string()
    }

    #[tokio::test]
    async fn who_may_see_what() {
        let sessions = Sessions::new(MemoryStore::default(), &SessionConfig::new("http://localhost")).unwrap();
        let (ada, bob) = (cookie(&sessions, "ada", &[]).await, cookie(&sessions, "bob", &["ADMIN"]).await);
        let orders = Arc::new(vec![("ada".to_string(), "Tea".to_string())]);
        let client = TestClient::new(app(Shop { auth: Auth::new().with_sessions(sessions), orders }));
        let get = async |path: &str, cookie: &str| client.get(path).header("Cookie", cookie).send().await;

        assert_eq!(client.get("/orders").send().await.status(), 401);
        assert_eq!(get("/orders", &ada).await.text(), "Tea");
        assert_eq!(get("/orders", &bob).await.text(), "");
        assert_eq!(get("/orders/0", &bob).await.text(), "Tea");
        assert_eq!(get("/orders/7", &ada).await.status(), 404);
        assert_eq!(client.delete("/admin/orders").header("Cookie", &ada).send().await.status(), 403);
        assert_eq!(client.delete("/admin/orders").header("Cookie", &bob).send().await.status(), 200);
    }
}
