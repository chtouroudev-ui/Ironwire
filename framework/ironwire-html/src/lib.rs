//! HTML pages for `ironwire-web` applications, from templates that `askama` checks when the
//! program is compiled: a field that is not there does not compile.
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.
//!
//! What a template prints is escaped, so what a user wrote stays text: `<b>` is shown as
//! `<b>`. That holds between tags and in attributes with quotes. It does not hold for the
//! filter `safe`, which says that something is HTML already, nor for a template whose name
//! does not end in `.html`, such as `.txt`. And no escaping makes a link harmless that a
//! user has written, such as `javascript:...`. For that, each page comes with
//! [`POLICY`]: a browser runs no script in it that is not a file of this site.
//!
//! ```
//! use ironwire_html::{Page, SeeOther, Template, askama};
//! use ironwire_web::{AppError, Form, Router, get};
//!
//! // Or `path = "hello.html"`, for a file in the folder `templates` of your crate.
//! #[derive(Template)]
//! #[template(askama = askama, source = "<h1>Hello, {{ name }}!</h1>", ext = "html")]
//! struct Hello {
//!     name: String,
//! }
//!
//! #[derive(serde::Deserialize)]
//! struct New {
//!     name: String,
//! }
//!
//! async fn hello() -> Page<Hello> {
//!     Page(Hello { name: "<script>".to_string() })
//! }
//!
//! // After a form, send the browser elsewhere: then nobody sends it again by accident.
//! async fn add(Form(new): Form<New>) -> Result<SeeOther, AppError> {
//!     SeeOther::to("/")
//! }
//!
//! let app = Router::new().route("/", get(hello).post(add)).with_state(());
//! ```

pub use askama;
pub use askama::Template;

use ironwire_web::{AppError, HeaderValue, IntoResponse, Response, StatusCode, header};

/// What a browser may do with a page: scripts, styles, pictures and requests only from and to
/// this site, and no script or style that is written into the page itself. Forms only go to
/// this site, and no page can show it in a frame.
///
/// A page that needs more says so itself:
/// `([(header::CONTENT_SECURITY_POLICY, "...")], Page(...))`.
pub const POLICY: &str = "default-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; \
     frame-ancestors 'none'";

/// An answer with the HTML that a template gives, and with [`POLICY`]. 500 if it fails.
#[derive(Clone, Copy, Debug)]
pub struct Page<T>(pub T);

impl<T: Template> IntoResponse for Page<T> {
    fn into_response(self) -> Response {
        // All of it, before the first byte leaves: half a page helps nobody.
        let text = match self.0.render() {
            Ok(text) => text,
            Err(error) => return AppError::internal(error).into_response(),
        };
        let mut response = Response::new(text.into());
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
        headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(POLICY));
        headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        response
    }
}

/// Sends the browser to another page of this site, which it asks for with GET.
#[derive(Clone, Debug)]
pub struct SeeOther(HeaderValue);

impl SeeOther {
    /// An error unless `path` begins with one `/` and stays on this site, so a client cannot
    /// choose another one. Encode what you put into it, as `askama` does with `urlencode`.
    pub fn to(path: &str) -> Result<SeeOther, AppError> {
        // Browsers read `\` as `/`, and leave out tabs and ends of lines.
        let is_here = path.starts_with('/') && !path.starts_with("//") && !path.contains('\\');
        if !is_here || !path.bytes().all(|it| it.is_ascii_graphic()) {
            return Err(AppError::bad_request("That is not a page of this site."));
        }
        HeaderValue::from_str(path).map(SeeOther).map_err(AppError::internal)
    }
}

impl IntoResponse for SeeOther {
    fn into_response(self) -> Response {
        let mut response = StatusCode::SEE_OTHER.into_response();
        response.headers_mut().insert(header::LOCATION, self.0);
        response
    }
}
