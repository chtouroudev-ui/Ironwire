//! E-mail from `ironwire-web` applications, over SMTP.
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.
//!
//! ```no_run
//! use ironwire_mail::{Mail, MailConfig, Mailer};
//! use ironwire_web::AppError;
//!
//! # fn start() -> std::io::Result<()> {
//! let mailer = Mailer::new(&MailConfig::from_env()?)?;
//! # Ok(())
//! # }
//! # async fn handler(mailer: Mailer) -> Result<(), AppError> {
//! let mail = Mail::to(("Ada", "ada@example.org"))
//!     .subject("Your order")
//!     .text("It is on its way.")
//!     .html("<p>It is on its way.</p>");
//! mailer.send(&mail).await?;
//! # Ok(())
//! # }
//! ```
//!
//! **A mail cannot be undone, and a transaction can**: do not send one inside a
//! transaction, nor before it is committed. If it must not be lost either, publish an
//! event with `ironwire-messaging` in the transaction, and send the mail in its handler.

mod config;
mod error;
mod mail;
mod mailer;
#[cfg(feature = "testing")]
pub mod testing;

pub use config::{MailConfig, Tls};
pub use error::MailError;
pub use mail::{Mail, Recipient};
pub use mailer::Mailer;
