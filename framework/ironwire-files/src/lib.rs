//! Files that clients send and get, for an `ironwire-web` application: on a disk, or in a store that speaks S3.
//!
//! ```no_run
//! use ironwire_files::{Files, FilesConfig, Upload, Uploads, download};
//! use ironwire_web::{AppError, FromRef, Json, Router, State, get, post};
//! use std::time::Duration;
//!
//! #[derive(Clone)]
//! struct App {
//!     files: Files,
//!     uploads: Uploads,
//! }
//! # impl FromRef<App> for Files { fn from_ref(app: &App) -> Files { app.files.clone() } }
//! # impl FromRef<App> for Uploads { fn from_ref(app: &App) -> Uploads { app.uploads.clone() } }
//!
//! /// Each photo goes to the store while the client sends it, and is never whole in memory.
//! async fn photos(State(files): State<Files>, mut upload: Upload) -> Result<Json<Vec<String>>, AppError> {
//!     let mut links = Vec::new();
//!     while let Some(part) = upload.next().await? {
//!         if part.is_file() {
//!             let photo = files.save(part).await?;
//!             // Keep `photo` in a table, and ask who may see it.
//!             links.push(files.link(&photo, Duration::from_secs(300)).await?);
//!         }
//!     }
//!     Ok(Json(links))
//! }
//!
//! # fn main() -> std::io::Result<()> {
//! let files = Files::new(FilesConfig::from_env()?)?;
//! let uploads = Uploads::of(&["image/png", "image/jpeg"]).max_file(5 << 20);
//! let app = Router::new()
//!     // How long the whole upload can take.
//!     .route("/photos", post(photos).streamed(Duration::from_secs(600)))
//!     .route("/files", get(download))
//!     .with_state(App { files, uploads });
//! # let _ = app;
//! # Ok(())
//! # }
//! ```
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.

mod config;
mod form;
mod link;
mod store;
mod upload;

pub use config::{DiskConfig, FilesConfig, S3Config};
pub use link::{Signed, download};
pub use store::{Files, Saved};
pub use upload::{Part, Upload, Uploads};
