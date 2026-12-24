//! Sign-in for `ironwire-web` applications.
//!
//! UNPROVEN, and it has had NO OUTSIDE SECURITY REVIEW. The cryptography is
//! that of maintained crates (`jsonwebtoken` on `aws-lc-rs`, `openidconnect`);
//! this crate decides when to call it and what to do with the answer.
//!
//! ```no_run
//! use ironwire_security::{Auth, AuthUser, JwtConfig, JwtVerifier};
//! use ironwire_web::{Config, Router, Server, delete, get};
//!
//! async fn me(user: AuthUser) -> String {
//!     user.subject().to_string()
//! }
//!
//! async fn reset() -> &'static str {
//!     "done"
//! }
//!
//! #[tokio::main]
//! async fn main() -> std::io::Result<()> {
//!     ironwire_web::init_logging();
//!     let auth = Auth::new().with_jwt(JwtVerifier::new(JwtConfig::from_env()?)?);
//!     let admin = Router::new().route("/all", delete(reset)).route_layer(auth.require_role("ADMIN"));
//!     let app = Router::new().route("/me", get(me)).nest("/admin", admin).with_state(auth);
//!     Server::new(app, Config::from_env()?).run().await
//! }
//! ```

mod cors;
mod credentials;
mod fetch;
mod introspection;
mod jwks;
mod jwt;
mod logout;
mod oidc;
#[cfg(feature = "postgres")]
mod postgres;
#[cfg(feature = "redis")]
mod redis;
mod seal;
mod session;
#[cfg(feature = "testing")]
pub mod testing;
pub mod turns;
mod user;

/// What `framework/fuzz` needs, and nobody else gets.
#[cfg(fuzzing)]
#[doc(hidden)]
pub mod fuzzing {
    pub use crate::session::cookie_of;

    pub fn seal(key: &crate::SessionKey, purpose: &[u8], value: &[u8]) -> String {
        crate::seal::Seals::new(std::slice::from_ref(key)).seal(purpose, value).expect("it seals")
    }

    pub fn open(key: &crate::SessionKey, purpose: &[u8], text: &str) -> Option<Vec<u8>> {
        crate::seal::Seals::new(std::slice::from_ref(key)).open(purpose, text)
    }
}

pub use cors::Cors;
pub use credentials::{AccessToken, ClientCredentials, CredentialsConfig};
pub use introspection::{IntrospectionConfig, Introspector};
pub use jwks::KeyCache;
pub use jwt::{Algorithm, JwtConfig, JwtVerifier};
pub use oidc::{Oidc, OidcConfig};
#[cfg(feature = "postgres")]
pub use postgres::{PostgresStore, session_migrations};
#[cfg(feature = "redis")]
pub use redis::RedisStore;
pub use seal::{NotAKey, SessionKey};
pub use session::{MemoryStore, NewSession, SessionConfig, SessionStore, Sessions, Stored};
pub use user::{Auth, AuthUser, Guarded, Require};
