//! Who sends a request, and what they may do.

use crate::jwt::{JwtError, JwtVerifier};
use crate::session::Sessions;
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use ironwire_web::{AppError, FromRef, FromRequest, IntoResponse, Request, Response};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tower_layer::Layer;
use tower_service::Service;

/// The user who sends a request: by an access token in `Authorization`, or by
/// the session of a sign-in.
///
/// As an argument of a handler, it is a 401 if nobody is signed in;
/// `Result<AuthUser, AppError>` lets the handler decide. The state has to be an
/// `Auth`, or to have one that is `FromRef`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct AuthUser {
    issuer: String,
    subject: String,
    roles: Vec<String>,
    claims: Map<String, Value>,
}

impl AuthUser {
    /// A user that something other than this crate has authenticated, such as a
    /// test.
    pub fn new(issuer: impl Into<String>, subject: impl Into<String>, roles: Vec<String>) -> AuthUser {
        AuthUser { issuer: issuer.into(), subject: subject.into(), roles, claims: Map::new() }
    }

    pub(crate) fn with_claims(mut self, claims: Map<String, Value>) -> AuthUser {
        self.claims = claims;
        self
    }

    /// Who the user is (`sub`), for the issuer. It never changes, while a name
    /// or an e-mail address can go to someone else.
    pub fn subject(&self) -> &str {
        &self.subject
    }

    /// Who says so (`iss`). Two issuers can have the same subject.
    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    pub fn roles(&self) -> &[String] {
        &self.roles
    }

    /// Whether the user has the role, with the same capital letters.
    pub fn has_role(&self, role: &str) -> bool {
        self.roles.iter().any(|it| it == role)
    }

    /// 403 unless the user has the role: for a rule inside of a handler.
    pub fn require_role(&self, role: &str) -> Result<(), AppError> {
        if self.has_role(role) { Ok(()) } else { Err(forbidden()) }
    }

    /// A claim of the token, if it is there and fits the type.
    pub fn claim<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        self.claims.get(name).and_then(|it| T::deserialize(it).ok())
    }
}

/// Without the claims, which can have a name and an address.
impl fmt::Debug for AuthUser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = f.debug_struct("AuthUser");
        out.field("issuer", &self.issuer).field("subject", &self.subject).field("roles", &self.roles);
        out.finish_non_exhaustive()
    }
}

/// The roles in a claim. Its name can be a path with dots, but one that is a
/// URL has dots too, so the whole name goes first.
pub(crate) fn roles_in(claims: &Map<String, Value>, name: &str) -> Vec<String> {
    let nested = || {
        let mut parts = name.split('.');
        let first = claims.get(parts.next()?)?;
        parts.try_fold(first, |value, part| value.get(part))
    };
    match claims.get(name).or_else(nested) {
        Some(Value::String(text)) => text.split_whitespace().map(str::to_string).collect(),
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        _ => Vec::new(),
    }
}

fn unauthorized(challenge: &'static str, detail: &'static str) -> AppError {
    let error = AppError::new(StatusCode::UNAUTHORIZED).with_detail(detail);
    error.with_header(header::WWW_AUTHENTICATE, HeaderValue::from_static(challenge))
}

fn forbidden() -> AppError {
    AppError::new(StatusCode::FORBIDDEN).with_detail("You do not have the role that this needs.")
}

fn refused(error: JwtError) -> AppError {
    if let JwtError::NoKeys(_) = error {
        let answer = AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause(error);
        return answer.with_header(header::RETRY_AFTER, HeaderValue::from_static("30"));
    }
    unauthorized("Bearer error=\"invalid_token\"", "The access token is not valid.").with_cause(error)
}

/// How an application knows its users. Without `with_jwt` or `with_sessions`,
/// nobody is ever signed in.
#[derive(Clone, Default)]
pub struct Auth {
    jwt: Option<JwtVerifier>,
    sessions: Option<Sessions>,
    /// The same for clones only.
    id: Arc<()>,
}

/// The user of a request, and the `Auth` that says so. An application can have
/// several, and one must not take the word of another.
#[derive(Clone)]
struct Identified {
    by: Arc<()>,
    user: AuthUser,
}

impl Auth {
    pub fn new() -> Auth {
        Auth::default()
    }

    /// Accepts access tokens: `Authorization: Bearer ...`.
    pub fn with_jwt(mut self, verifier: JwtVerifier) -> Auth {
        self.jwt = Some(verifier);
        self.id = Arc::default();
        self
    }

    /// Accepts the session cookies of a sign-in: `Oidc::sessions`.
    pub fn with_sessions(mut self, sessions: Sessions) -> Auth {
        self.sessions = Some(sessions);
        self.id = Arc::default();
        self
    }

    /// A middleware for `route_layer`: 401 unless somebody is signed in, and
    /// 403 unless they have the role.
    pub fn require_role(&self, role: impl Into<String>) -> RequireRole {
        RequireRole { auth: self.clone(), role: Some(role.into().into()) }
    }

    /// A middleware for `route_layer`: 401 unless somebody is signed in.
    pub fn require_user(&self) -> RequireRole {
        RequireRole { auth: self.clone(), role: None }
    }

    /// The user of a request with this method and these headers.
    pub async fn authenticate(&self, method: &Method, headers: &HeaderMap) -> Result<AuthUser, AppError> {
        let mut tokens = headers.get_all(header::AUTHORIZATION).iter();
        if let Some(verifier) = &self.jwt
            && let Some(value) = tokens.next()
        {
            // A bad token is a 401 even if there is a session too.
            let token = value.to_str().ok().and_then(|it| it.split_once(' '));
            let token = token.filter(|it| it.0.eq_ignore_ascii_case("bearer")).map(|it| it.1.trim());
            let (Some(token), None) = (token, tokens.next()) else { return Err(refused(JwtError::Malformed)) };
            return verifier.verify(token).await.map_err(refused);
        }
        if let Some(sessions) = &self.sessions
            && let Some(user) = sessions.user(method, headers).await?
        {
            return Ok(user);
        }
        Err(unauthorized("Bearer", "Sign in first."))
    }

    /// As `authenticate`, once for each request.
    async fn identify(&self, request: &mut Request) -> Result<AuthUser, AppError> {
        if let Some(known) = request.extensions().get::<Identified>()
            && Arc::ptr_eq(&known.by, &self.id)
        {
            return Ok(known.user.clone());
        }
        let user = self.authenticate(request.method(), request.headers()).await?;
        request.extensions_mut().insert(Identified { by: self.id.clone(), user: user.clone() });
        Ok(user)
    }
}

impl<S: Sync> FromRequest<S> for AuthUser
where
    Auth: FromRef<S>,
{
    type Rejection = AppError;

    async fn from_request(request: &mut Request, state: &S) -> Result<AuthUser, AppError> {
        Auth::from_ref(state).identify(request).await
    }
}

/// Lets a request pass if its user has a role. `Auth::require_role` makes it.
#[derive(Clone)]
pub struct RequireRole {
    auth: Auth,
    role: Option<Arc<str>>,
}

impl<S> Layer<S> for RequireRole {
    type Service = Guarded<S>;

    fn layer(&self, inner: S) -> Guarded<S> {
        Guarded { rule: self.clone(), inner }
    }
}

/// What `RequireRole` makes of a service.
#[derive(Clone)]
pub struct Guarded<S> {
    rule: RequireRole,
    inner: S,
}

impl<S> Service<Request> for Guarded<S>
where
    S: Service<Request, Response = Response> + Clone + Send + 'static,
    S::Future: Send,
{
    type Response = Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut request: Request) -> Self::Future {
        // The one that was polled, as `tower` asks.
        let clone = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, clone);
        let rule = self.rule.clone();
        Box::pin(async move {
            let user = match rule.auth.identify(&mut request).await {
                Ok(user) => user,
                Err(error) => return Ok(error.into_response()),
            };
            if let Some(role) = &rule.role
                && let Err(error) = user.require_role(role)
            {
                return Ok(error.into_response());
            }
            inner.call(request).await
        })
    }
}
