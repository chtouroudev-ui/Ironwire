//! What a handler can take.

use crate::body::CollectError;
use crate::params::Params;
use crate::server::Context;
use crate::{AppError, Body, IntoResponse, InvalidField, Request, Response};
use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

/// What a handler can take as an argument.
///
/// Arguments are read from left to right. `Json`, `Form`, `Bytes`, `String` and
/// `Request` take the body, so a handler can have one of them.
///
/// An argument of your own, here the language that a client asks for:
///
/// ```
/// use ironwire_web::{AppError, FromRequest, Request, Router, get};
///
/// struct Language(String);
///
/// impl<S: Sync> FromRequest<S> for Language {
///     type Rejection = AppError;
///
///     async fn from_request(request: &mut Request, _: &S) -> Result<Language, AppError> {
///         let field = request.headers().get("accept-language").and_then(|it| it.to_str().ok());
///         Ok(Language(field.unwrap_or("en").to_string()))
///     }
/// }
///
/// async fn hello(Language(language): Language) -> String {
///     format!("you read {language}")
/// }
///
/// let app = Router::new().route("/", get(hello)).with_state(());
/// # let _ = app;
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be an argument of a handler here",
    label = "a request does not give this",
    note = "`T` in `Json<T>`, `Form<T>`, `Path<T>` and `Query<T>` needs `#[derive(serde::Deserialize)]`",
    note = "`T` in `State<T>` is the state that `with_state` gets, or a part of it with `impl FromRef<TheState> for T`",
    note = "`T` in `Valid<Json<T>>` and `Valid<Form<T>>` needs `impl Validate for T` too"
)]
pub trait FromRequest<S>: Sized {
    /// The response if it cannot be read.
    type Rejection: IntoResponse;

    /// Whether it takes the body. A body is there once, so a handler with two such arguments does
    /// not compile. An argument of your own that takes the body has to say so.
    const TAKES_BODY: bool = false;

    fn from_request(
        request: &mut Request,
        state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send;
}

/// Gives a handler its error, instead of answering with it.
impl<S: Sync, T: FromRequest<S>> FromRequest<S> for Result<T, T::Rejection> {
    type Rejection = Infallible;

    const TAKES_BODY: bool = T::TAKES_BODY;

    async fn from_request(request: &mut Request, state: &S) -> Result<Self, Infallible> {
        Ok(T::from_request(request, state).await)
    }
}

impl IntoResponse for Infallible {
    fn into_response(self) -> Response {
        match self {}
    }
}

/// The application's state, or a part of it that is `FromRef`.
#[derive(Clone, Copy, Debug)]
pub struct State<T>(pub T);

/// How to get a part of a state.
///
/// ```
/// # use ironwire_web::FromRef;
/// #[derive(Clone)]
/// struct Shop {
///     name: &'static str,
///     page_size: u32,
/// }
///
/// #[derive(Clone)]
/// struct PageSize(u32);
///
/// // Now a handler of an application with a `Shop` can take `State<PageSize>`.
/// impl FromRef<Shop> for PageSize {
///     fn from_ref(shop: &Shop) -> PageSize {
///         PageSize(shop.page_size)
///     }
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "the state `{S}` has no `{Self}` in it",
    label = "not the state, nor a part of it",
    note = "give `with_state` a `{Self}`, or write `impl FromRef<{S}> for {Self}`"
)]
pub trait FromRef<S> {
    fn from_ref(state: &S) -> Self;
}

impl<T: Clone> FromRef<T> for T {
    fn from_ref(state: &T) -> T {
        state.clone()
    }
}

impl<S: Sync, T: FromRef<S>> FromRequest<S> for State<T> {
    type Rejection = Infallible;

    async fn from_request(_: &mut Request, state: &S) -> Result<Self, Infallible> {
        Ok(State(T::from_ref(state)))
    }
}

/// The parameters of the path: one value, a tuple, or a struct with their
/// names. 400 if they do not fit.
#[derive(Clone, Copy, Debug)]
pub struct Path<T>(pub T);

/// The pattern of the route, such as `/users/:id`.
#[derive(Clone)]
pub(crate) struct Pattern(pub Arc<str>);

fn bad_field(what: &'static str, field: InvalidField) -> AppError {
    AppError::bad_request(what).with_fields(vec![field])
}

impl<S: Sync, T: DeserializeOwned> FromRequest<S> for Path<T> {
    type Rejection = AppError;

    async fn from_request(request: &mut Request, _: &S) -> Result<Self, AppError> {
        let Some(Pattern(pattern)) = request.extensions().get() else {
            return Err(AppError::internal("Path is only for a handler of a route"));
        };
        let read = Params::of_path(pattern, request.uri().path()).and_then(Params::read);
        read.map(Path).map_err(|it| bad_field("The path is not valid.", it))
    }
}

/// The query, as a struct or a map. 400 if it does not fit.
#[derive(Clone, Copy, Debug)]
pub struct Query<T>(pub T);

impl<S: Sync, T: DeserializeOwned> FromRequest<S> for Query<T> {
    type Rejection = AppError;

    async fn from_request(request: &mut Request, _: &S) -> Result<Self, AppError> {
        let read = Params::of_query(request.uri().query().unwrap_or("")).and_then(Params::read);
        read.map(Query).map_err(|it| bad_field("The query is not valid.", it))
    }
}

async fn whole_body(request: &mut Request) -> Result<Bytes, AppError> {
    let limit = request.extensions().get().map_or(usize::MAX, |it: &Context| it.config().max_body);
    std::mem::take(request.body_mut()).collect(limit).await.map_err(|error| match error {
        CollectError::TooLarge => AppError::new(StatusCode::PAYLOAD_TOO_LARGE),
        CollectError::Failed(cause) => AppError::bad_request("The body cannot be read.").with_cause(cause),
    })
}

impl<S: Sync> FromRequest<S> for Bytes {
    type Rejection = AppError;

    const TAKES_BODY: bool = true;

    async fn from_request(request: &mut Request, _: &S) -> Result<Self, AppError> {
        whole_body(request).await
    }
}

/// 400 if it is not UTF-8.
impl<S: Sync> FromRequest<S> for String {
    type Rejection = AppError;

    const TAKES_BODY: bool = true;

    async fn from_request(request: &mut Request, _: &S) -> Result<Self, AppError> {
        let bytes = Vec::from(whole_body(request).await?);
        String::from_utf8(bytes).map_err(|_| AppError::bad_request("The body is not UTF-8."))
    }
}

/// The fields of an HTML form that was sent with `method="post"`, as a struct or a map.
///
/// 415 for another `Content-Type`, also for a form with files; 400 if it cannot be read, and
/// 422 with the field if it does not fit the type. A field that was left empty is `None` for
/// an `Option`. A box that was ticked is `true`; one that was not is not sent at all, so its
/// field needs `#[serde(default)]`. A name can be there once only.
///
/// A page of another site can send a form with the cookies of a user. The sessions of
/// `ironwire-security` refuse that; whoever reads cookies without them has to.
#[derive(Clone, Copy, Debug)]
pub struct Form<T>(pub T);

impl<S: Sync, T: DeserializeOwned> FromRequest<S> for Form<T> {
    type Rejection = AppError;

    const TAKES_BODY: bool = true;

    async fn from_request(request: &mut Request, _: &S) -> Result<Self, AppError> {
        let kind = request.headers().get(header::CONTENT_TYPE).and_then(|it| it.to_str().ok());
        let kind = kind.and_then(|it| it.split(';').next()).unwrap_or("").trim();
        if !kind.eq_ignore_ascii_case("application/x-www-form-urlencoded") {
            let error = AppError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE);
            return Err(error.with_detail("The Content-Type has to be application/x-www-form-urlencoded."));
        }
        let bytes = whole_body(request).await?;
        let text = std::str::from_utf8(&bytes).map_err(|_| AppError::bad_request("The form is not UTF-8."))?;
        let fields = Params::of_form(text).map_err(|it| bad_field("The form is not valid.", it))?;
        fields.read().map(Form).map_err(|field| {
            let error = AppError::new(StatusCode::UNPROCESSABLE_ENTITY);
            error.with_detail("The form does not have the expected fields.").with_fields(vec![field])
        })
    }
}

/// JSON, read or written with `serde_json`.
///
/// As an argument: 415 unless `Content-Type` is `application/json` or ends in
/// `+json`, 400 if the body is not JSON, and 422 with the field if it does not
/// fit the type.
#[derive(Clone, Copy, Debug)]
pub struct Json<T>(pub T);

fn is_json(headers: &HeaderMap) -> bool {
    let Some(value) = headers.get(header::CONTENT_TYPE).and_then(|it| it.to_str().ok()) else { return false };
    let kind = value.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    kind == "application/json" || (kind.starts_with("application/") && kind.ends_with("+json"))
}

/// Says for the client what `serde` found. Its own text can name a type of
/// the program, or hold what a custom `Deserialize` says.
fn json_field(error: &serde_path_to_error::Error<serde_json::Error>) -> InvalidField {
    let text = error.inner().to_string();
    // `serde` names the field, but reports it at the object that it is in.
    let named = || text.split('`').nth(1).unwrap_or("").to_string();
    let (name, message) = if text.starts_with("missing field") {
        (named(), "is required")
    } else if text.starts_with("unknown field") {
        (named(), "is not known")
    } else if text.starts_with("duplicate field") {
        (named(), "is given twice")
    } else if text.starts_with("unknown variant") {
        (String::new(), "is not one of the allowed values")
    } else if text.starts_with("invalid type") {
        (String::new(), "has the wrong type")
    } else if text.starts_with("invalid length") {
        (String::new(), "has the wrong length")
    } else if text.starts_with("invalid value") {
        (String::new(), "is out of range")
    } else {
        (String::new(), "is not valid")
    };
    let mut field = error.path().to_string();
    if field == "." {
        field.clear();
    }
    if !name.is_empty() && field.rsplit('.').next() != Some(&name) {
        if !field.is_empty() {
            field.push('.');
        }
        field.push_str(&name);
    }
    InvalidField { field, message: message.to_string() }
}

impl<S: Sync, T: DeserializeOwned> FromRequest<S> for Json<T> {
    type Rejection = AppError;

    const TAKES_BODY: bool = true;

    async fn from_request(request: &mut Request, _: &S) -> Result<Self, AppError> {
        if !is_json(request.headers()) {
            let error = AppError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE);
            return Err(error.with_detail("The Content-Type has to be application/json."));
        }
        let bytes = whole_body(request).await?;
        let not_json = || AppError::bad_request("The body is not valid JSON.");
        let mut reader = serde_json::Deserializer::from_slice(&bytes);
        let value = serde_path_to_error::deserialize(&mut reader).map_err(|error| {
            if error.inner().is_data() {
                AppError::new(StatusCode::UNPROCESSABLE_ENTITY)
                    .with_detail("The body does not have the expected fields.")
                    .with_fields(vec![json_field(&error)])
            } else {
                not_json()
            }
        })?;
        reader.end().map_err(|_| not_json())?;
        Ok(Json(value))
    }
}

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        match serde_json::to_vec(&self.0) {
            Ok(body) => {
                let mut response = Response::new(body.into());
                let kind = HeaderValue::from_static("application/json");
                response.headers_mut().insert(header::CONTENT_TYPE, kind);
                response
            }
            Err(error) => AppError::internal(error).into_response(),
        }
    }
}

impl<S: Sync> FromRequest<S> for Method {
    type Rejection = Infallible;

    async fn from_request(request: &mut Request, _: &S) -> Result<Self, Infallible> {
        Ok(request.method().clone())
    }
}

impl<S: Sync> FromRequest<S> for Uri {
    type Rejection = Infallible;

    async fn from_request(request: &mut Request, _: &S) -> Result<Self, Infallible> {
        Ok(request.uri().clone())
    }
}

impl<S: Sync> FromRequest<S> for HeaderMap {
    type Rejection = Infallible;

    async fn from_request(request: &mut Request, _: &S) -> Result<Self, Infallible> {
        Ok(request.headers().clone())
    }
}

/// The whole request, with its body. The arguments after it find it empty.
impl<S: Sync> FromRequest<S> for Request {
    type Rejection = Infallible;

    const TAKES_BODY: bool = true;

    async fn from_request(request: &mut Request, _: &S) -> Result<Self, Infallible> {
        Ok(std::mem::replace(request, Request::new(Body::default())))
    }
}

/// The ID of the request, which is in the log and in `X-Request-Id`.
///
/// It is the one that the client sent, if that has 1 to 128 letters, digits,
/// `-`, `_`, `.` or `:`, so that one ID can follow a request through several
/// services.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestId(pub Arc<str>);

impl<S: Sync> FromRequest<S> for RequestId {
    type Rejection = AppError;

    async fn from_request(request: &mut Request, _: &S) -> Result<Self, AppError> {
        let context: Option<&Context> = request.extensions().get();
        context.map(|it| it.id.clone()).ok_or_else(|| AppError::internal("the request has no ID"))
    }
}

/// The address that the connection comes from. Behind a proxy, the proxy's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerAddr(pub SocketAddr);

impl PeerAddr {
    /// That of a request which has these extensions. `None` if it did not come
    /// over a network, as in a test.
    pub fn of(extensions: &http::Extensions) -> Option<PeerAddr> {
        extensions.get::<Context>()?.peer.map(PeerAddr)
    }

    /// What to count one client by: its IPv4 address, or its /64 network of IPv6,
    /// since somebody who has one address of that has all of them.
    pub fn network(&self) -> IpAddr {
        match self.0.ip().to_canonical() {
            IpAddr::V6(it) => IpAddr::V6((u128::from(it) & (u128::MAX << 64)).into()),
            it => it,
        }
    }
}

impl<S: Sync> FromRequest<S> for PeerAddr {
    type Rejection = AppError;

    async fn from_request(request: &mut Request, _: &S) -> Result<Self, AppError> {
        PeerAddr::of(request.extensions()).ok_or_else(|| AppError::internal("the connection has no address"))
    }
}
