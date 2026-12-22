//! Settings from files, with profiles. What the environment says goes first.
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.
//!
//! ```no_run
//! use ironwire_config::Settings;
//! use ironwire_web::Config;
//!
//! # fn main() -> std::io::Result<()> {
//! // The names of those that no file of settings may have.
//! let settings = Settings::from_env(&["DATABASE_URL"])?;
//! let config = Config::from_variables(settings.variables())?;
//! let page_size = settings.optional("PAGE_SIZE")?.unwrap_or(50);
//! // After all of them were read: is one misspelled?
//! settings.check_unused()?;
//! # let _: (Config, u32) = (config, page_size);
//! # Ok(())
//! # }
//! ```
//!
//! A setting has the name of its variable. In a file, a table can hold the first part of
//! it: these two lines are `PORT` and `STOCK_URL`.
//!
//! ```toml
//! port = 8080
//! stock.url = "http://stock:8080"
//! ```
//!
//! Where a value comes from, the first that has one:
//!
//! 1. the environment;
//! 2. `config.<profile>.toml` of each profile in `PROFILES`, such as `prod,eu`, the last
//!    one first;
//! 3. `config.toml`.
//!
//! The files are in the directory of `CONFIG_DIR`, or else in the current one. They are
//! read once, by `from_env`.
//!
//! **Secrets** do not belong into files that are copied around. A file that has one of the
//! names that `from_env` is given is an error. Such a value comes from the environment, or
//! from a file with nothing else, which `<NAME>_FILE` names, as Docker and Kubernetes make
//! them: `DATABASE_URL_FILE=/run/secrets/database_url`.
//!
//! No error and no `Debug` has a value.

mod read;
mod settings;

pub use settings::{Origin, Settings};
