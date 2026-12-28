//! HTTP calls to other services, for applications of `ironwire-web`.
//!
//! UNPROVEN, as all of `framework/`; HTTP and TLS are the work of `reqwest`,
//! `hyper` and `rustls`.
//!
//! ```no_run
//! use ironwire_client::{Caller, Client, ClientConfig};
//! use ironwire_web::{AppError, Json, Path, Router, State, StatusCode, get};
//!
//! #[derive(serde::Deserialize, serde::Serialize)]
//! struct Item {
//!     id: i64,
//!     name: String,
//! }
//!
//! async fn show(State(stock): State<Client>, caller: Caller, Path(id): Path<i64>) -> Result<Json<Item>, AppError> {
//!     let answer = stock.get("/items").segment(id).caller(&caller).send().await?;
//!     if answer.status() == StatusCode::NOT_FOUND {
//!         return Err(AppError::not_found());
//!     }
//!     Ok(Json(answer.json()?))
//! }
//!
//! # fn main() -> std::io::Result<()> {
//! let stock = Client::new(ClientConfig::from_env()?.with_base_url("http://stock:8080"))?;
//! let app = Router::new().route("/items/:id", get(show)).with_state(stock);
//! # Ok(())
//! # }
//! ```

#[cfg(feature = "blocking")]
mod blocking;
mod breaker;
mod call;
mod caller;
mod config;
mod error;
mod names;

#[cfg(feature = "blocking")]
pub use blocking::BlockingClient;
pub use call::{Answer, Call};
pub use caller::Caller;
pub use config::ClientConfig;
pub use error::{ClientError, Failure};

use breaker::Breakers;
use config::{check_target, check_url};
use http::Method;
use ironwire_web::measure::{self, Source};
use ironwire_web::settings::invalid;
use names::Names;
use reqwest::{Url, redirect};
use std::fmt;
use std::io;
use std::sync::Arc;

/// Sends requests to other services. A clone is cheap, and shares the
/// connections. Keep one in the state of the application.
#[derive(Clone)]
pub struct Client(Arc<Inner>);

struct Inner {
    http: reqwest::Client,
    config: ClientConfig,
    /// The base URL, without a `/` at its end.
    base: Option<String>,
    breakers: Breakers,
    names: Names,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").field("config", &self.0.config).finish_non_exhaustive()
    }
}

/// The scheme, the host and the port, which are what a service is here.
fn origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

impl Client {
    pub fn new(config: ClientConfig) -> io::Result<Client> {
        config.check()?;
        let base = config.base_url.as_deref().map(|text| {
            let url = check_url(text).map_err(|what| invalid(format!("the base URL: {what}")))?;
            if url.query().is_some() || url.fragment().is_some() {
                return Err(invalid("the base URL has a query or a fragment"));
            }
            Ok(url.as_str().trim_end_matches('/').to_string())
        });
        let http = reqwest::Client::builder();
        let http = if config.never_proxy { http.no_proxy() } else { http };
        let http = http
            .connect_timeout(config.connect_timeout)
            // Only to the same origin: no header and no body goes elsewhere.
            .redirect(redirect::Policy::custom(|attempt| {
                let is_same = attempt.previous().first().is_some_and(|it| it.origin() == attempt.url().origin());
                if is_same && attempt.previous().len() <= 5 { attempt.follow() } else { attempt.stop() }
            }))
            .referer(false)
            // `Call::send` does that, and knows what is safe to repeat.
            .retry(reqwest::retry::never())
            .build()
            .map_err(io::Error::other)?;
        let breakers = Breakers::new(config.max_failures, config.left_alone);
        let inner = Arc::new(Inner { http, base: base.transpose()?, breakers, config, names: Names::default() });
        let source: Arc<dyn Source> = inner.clone();
        measure::add_source(Arc::downgrade(&source));
        Ok(Client(inner))
    }

    /// A request to a path that starts with `/`, below the base URL, or to a
    /// whole URL.
    ///
    /// **Put no value in it**, such as an ID from a request: `Call::segment` and
    /// `Call::query` add those, encoded. A path that would not be sent exactly as
    /// it is written, such as one with `..`, `\`, a space or `é`, is an error of
    /// `send`, but a `?` in a value starts a query and nothing can tell. A URL
    /// from outside can name any machine of your network.
    pub fn request(&self, method: Method, url: &str) -> Call {
        let url = match &self.0.base {
            Some(base) if url.starts_with('/') => check_target(&format!("{base}{url}")),
            None if url.starts_with('/') => Err("the client has no base URL"),
            _ => check_target(url),
        };
        Call::new(self.clone(), method, url)
    }

    pub fn get(&self, url: &str) -> Call {
        self.request(Method::GET, url)
    }

    pub fn post(&self, url: &str) -> Call {
        self.request(Method::POST, url)
    }

    pub fn put(&self, url: &str) -> Call {
        self.request(Method::PUT, url)
    }

    pub fn patch(&self, url: &str) -> Call {
        self.request(Method::PATCH, url)
    }

    pub fn delete(&self, url: &str) -> Call {
        self.request(Method::DELETE, url)
    }
}
