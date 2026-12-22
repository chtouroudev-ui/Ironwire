//! Which pages of other sites may read the answers.

use http::{HeaderName, HeaderValue, Method, header};
use ironwire_web::settings::{invalid, list};
use reqwest::Url;
use std::io;
use std::time::Duration;
use tower_http::cors::CorsLayer;

/// Other sites whose pages may call this application from a browser. Without
/// it, or with an empty list, none may: that is how browsers treat an answer
/// without CORS headers.
///
/// These pages send an access token. They cannot use the session cookie, which
/// is for the application's own pages.
///
/// Add the layer last, around everything, since the browser's question before
/// a request (`OPTIONS`) has no token:
///
/// ```
/// use ironwire_security::Cors;
/// use ironwire_web::{Router, get};
///
/// # fn main() -> std::io::Result<()> {
/// let cors = Cors::allow(["https://app.example.com"])?;
/// let app = Router::new().route("/", get(async || "hello")).layer(cors.layer()).with_state(());
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, Default)]
pub struct Cors {
    origins: Vec<HeaderValue>,
}

impl Cors {
    /// Allows these origins, such as `https://app.example.com`. There is no
    /// `*`: an API that is open to every page needs `tower_http::cors` itself.
    pub fn allow<T: AsRef<str>>(origins: impl IntoIterator<Item = T>) -> io::Result<Cors> {
        let origins = origins.into_iter().map(|it| {
            let origin = it.as_ref();
            // It is compared with what browsers send, letter by letter.
            let same = Url::parse(origin).is_ok_and(|it| it.origin().ascii_serialization() == origin);
            if !same || !(origin.starts_with("https://") || origin.starts_with("http://")) {
                return Err(invalid(format!("{origin:?} is not an origin, such as https://app.example.com")));
            }
            HeaderValue::from_str(origin).map_err(|_| invalid("an origin is not ASCII"))
        });
        Ok(Cors { origins: origins.collect::<io::Result<_>>()? })
    }

    /// Allows the origins in `CORS_ORIGINS`, with commas between them. None if
    /// it is not set.
    pub fn from_env() -> io::Result<Cors> {
        Cors::allow(list::<String>(&|name| std::env::var(name).ok(), "CORS_ORIGINS")?.unwrap_or_default())
    }

    /// The middleware, for `Router::layer`.
    pub fn layer(&self) -> CorsLayer {
        if self.origins.is_empty() {
            return CorsLayer::new();
        }
        let id = HeaderName::from_static("x-request-id");
        CorsLayer::new()
            .allow_origin(self.origins.clone())
            .allow_methods([Method::GET, Method::POST, Method::PUT, Method::PATCH, Method::DELETE])
            .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE, id.clone()])
            .expose_headers([id])
            .max_age(Duration::from_secs(600))
    }
}
