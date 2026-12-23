//! The users of an LDAP directory, such as OpenLDAP or Active Directory, for
//! `ironwire-web` applications.
//!
//! UNPROVEN, and it has had NO OUTSIDE SECURITY REVIEW. See `docs/trust.md`.
//!
//! ```no_run
//! use ironwire_ldap::Directory;
//! use ironwire_security::Sessions;
//! use ironwire_web::{AppError, HeaderMap, IntoResponse, Json, Method, PeerAddr, Response, State, StatusCode, header};
//!
//! #[derive(Clone)]
//! struct App {
//!     directory: Directory,
//!     sessions: Sessions,
//! }
//!
//! #[derive(serde::Deserialize)]
//! struct SignIn {
//!     name: String,
//!     password: String,
//! }
//!
//! async fn sign_in(
//!     State(app): State<App>,
//!     peer: PeerAddr,
//!     method: Method,
//!     headers: HeaderMap,
//!     Json(form): Json<SignIn>,
//! ) -> Result<Response, AppError> {
//!     let Some(person) = app.directory.sign_in(Some(peer), &form.name, &form.password).await? else {
//!         return Err(AppError::new(StatusCode::UNAUTHORIZED).with_detail("The name or the password is wrong."));
//!     };
//!     let cookie = app.sessions.begin(&method, &headers, person.user()).await?;
//!     Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)], ()).into_response())
//! }
//! ```

mod config;
mod directory;
mod error;

pub use config::{LdapConfig, Tls};
pub use directory::{Directory, Person};
pub use error::DirectoryError;
