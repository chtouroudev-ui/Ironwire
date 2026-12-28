//! Who sends a request, and what they may do.

use crate::introspection::Introspector;
use crate::jwt::{JwtError, JwtVerifier};
use crate::session::Sessions;
use http::{Extensions, HeaderMap, HeaderValue, Method, StatusCode, header};
use ironwire_web::{AppError, FromRef, FromRequest, IntoResponse, PeerAddr, Request, Response};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::SystemTime;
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
    /// Sessions from before there were any have none.
    #[serde(default)]
    scopes: Vec<String>,
    claims: Map<String, Value>,
    /// Each time from the token or the session itself.
    #[serde(skip)]
    expires: Option<SystemTime>,
}

impl AuthUser {
    /// A user that something other than this crate has authenticated, such as a
    /// test.
    pub fn new(issuer: impl Into<String>, subject: impl Into<String>, roles: Vec<String>) -> AuthUser {
        let (issuer, subject) = (issuer.into(), subject.into());
        AuthUser { issuer, subject, roles, scopes: Vec::new(), claims: Map::new(), expires: None }
    }

    /// The same user with these scopes instead of others.
    pub fn with_scopes(mut self, scopes: Vec<String>) -> AuthUser {
        self.scopes = scopes;
        self
    }

    pub(crate) fn with_claims(mut self, claims: Map<String, Value>) -> AuthUser {
        self.claims = claims;
        self
    }

    /// The same user, who is signed in until then.
    pub fn with_expires(mut self, expires: Option<SystemTime>) -> AuthUser {
        self.expires = expires;
        self
    }

    /// Until when the user is signed in: the end of the access token, with the leeway that its check allows, or
    /// the latest end of the session. `None` if nobody knows. One request is over long before. What stays open,
    /// such as a stream, has to look at it.
    ///
    /// It does not know of a token that is revoked, of a sign-out, or of a session that ends since nobody uses it.
    pub fn expires(&self) -> Option<SystemTime> {
        self.expires
    }

    /// The user whom a middleware of `Auth` has let pass with this request.
    #[doc(hidden)]
    pub fn of(extensions: &Extensions) -> Option<&AuthUser> {
        extensions.get::<Identified>().map(|it| &it.user)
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

    /// What the user, or whoever else gave out the access token, lets its holder
    /// do (`scope`, or `scp`). A sign-in in a browser has none: its user is there
    /// in person.
    pub fn scopes(&self) -> &[String] {
        &self.scopes
    }

    pub fn has_scope(&self, scope: &str) -> bool {
        self.scopes.iter().any(|it| it == scope)
    }

    /// 403 unless the access token has the scope: for a rule inside of a handler.
    pub fn require_scope(&self, scope: &str) -> Result<(), AppError> {
        if self.has_scope(scope) { Ok(()) } else { Err(insufficient(scope)) }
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
        out.field("scopes", &self.scopes).field("expires", &self.expires);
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

/// The scopes of an access token. Some servers call them `scp`.
pub(crate) fn scopes_in(claims: &Map<String, Value>) -> Vec<String> {
    roles_in(claims, if claims.contains_key("scope") { "scope" } else { "scp" })
}

/// Whether a token is only good with a proof that its sender has some key
/// (RFC 7800). Without the check of that proof, it could be a stolen one.
pub(crate) fn is_bound(claims: &Map<String, Value>) -> bool {
    claims.get("cnf").is_some_and(|it| !it.is_null())
}

/// The characters of RFC 6749. No others can be in the header of a refusal.
fn is_scope(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|it| matches!(it, 0x21 | 0x23..=0x5b | 0x5d..=0x7e))
}

fn insufficient(scope: &str) -> AppError {
    let error = AppError::new(StatusCode::FORBIDDEN).with_detail("The access token does not have the scope for this.");
    let named = if is_scope(scope) { format!(", scope=\"{scope}\"") } else { String::new() };
    let challenge = HeaderValue::try_from(format!("Bearer error=\"insufficient_scope\"{named}"));
    challenge.into_iter().fold(error, |error, it| error.with_header(header::WWW_AUTHENTICATE, it))
}

fn unauthorized(challenge: &'static str, detail: &'static str) -> AppError {
    let error = AppError::new(StatusCode::UNAUTHORIZED).with_detail(detail);
    error.with_header(header::WWW_AUTHENTICATE, HeaderValue::from_static(challenge))
}

fn forbidden() -> AppError {
    AppError::new(StatusCode::FORBIDDEN).with_detail("You do not have the role that this needs.")
}

fn refused(error: JwtError) -> AppError {
    let wait = match error {
        JwtError::NoKeys(_) => Some("30"),
        JwtError::NoAnswer(_) => Some("1"),
        _ => None,
    };
    if let Some(wait) = wait {
        let answer = AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause(error);
        return answer.with_header(header::RETRY_AFTER, HeaderValue::from_static(wait));
    }
    unauthorized("Bearer error=\"invalid_token\"", "The access token is not valid.").with_cause(error)
}

/// Who checks access tokens.
#[derive(Clone)]
enum Tokens {
    Here(JwtVerifier),
    /// The authorization server.
    There(Introspector),
}

/// How an application knows its users. Without any of the `with_` functions,
/// nobody is ever signed in.
#[derive(Clone, Default)]
pub struct Auth {
    tokens: Option<Tokens>,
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
        self.tokens = Some(Tokens::Here(verifier));
        self.id = Arc::default();
        self
    }

    /// Accepts access tokens as `with_jwt`, but asks the authorization server
    /// about them. It takes the place of `with_jwt`: one `Auth` has one of them.
    pub fn with_introspection(mut self, introspector: Introspector) -> Auth {
        self.tokens = Some(Tokens::There(introspector));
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
    pub fn require_role(&self, role: impl Into<String>) -> Require {
        Require { auth: self.clone(), rule: Rule::Role(role.into().into()) }
    }

    /// A middleware for `route_layer`: 401 unless somebody is signed in, and
    /// 403 unless their access token has the scope. The session of a browser has
    /// no scopes, so it never passes.
    ///
    /// # Panics
    ///
    /// If it cannot be the name of a scope, such as one with a space in it.
    pub fn require_scope(&self, scope: impl Into<String>) -> Require {
        let scope = scope.into();
        assert!(is_scope(&scope), "{scope:?} is not one scope");
        Require { auth: self.clone(), rule: Rule::Scope(scope.into()) }
    }

    /// A middleware for `route_layer`: 401 unless somebody is signed in.
    pub fn require_user(&self) -> Require {
        Require { auth: self.clone(), rule: Rule::User }
    }

    /// The user of a request with this method, these headers and extensions.
    pub async fn authenticate(
        &self,
        method: &Method,
        headers: &HeaderMap,
        extensions: &Extensions,
    ) -> Result<AuthUser, AppError> {
        let mut tokens = headers.get_all(header::AUTHORIZATION).iter();
        if let Some(verifier) = &self.tokens
            && let Some(value) = tokens.next()
        {
            // A bad token is a 401 even if there is a session too.
            let token = value.to_str().ok().and_then(|it| it.split_once(' '));
            let token = token.filter(|it| it.0.eq_ignore_ascii_case("bearer")).map(|it| it.1.trim());
            let (Some(token), None) = (token, tokens.next()) else { return Err(refused(JwtError::Malformed)) };
            let user = match verifier {
                Tokens::Here(verifier) => verifier.verify(token).await,
                Tokens::There(introspector) => introspector.verify(token, PeerAddr::of(extensions)).await,
            };
            return user.map_err(refused);
        }
        if let Some(sessions) = &self.sessions
            && let Some(user) = sessions.user(method, headers).await?
        {
            return Ok(user);
        }
        Err(unauthorized("Bearer", "Sign in first."))
    }

    /// As the argument `AuthUser` does, but asks again, whatever a middleware has found before: for who has taken something out of
    /// the headers. From then on, this is the user of the request.
    #[doc(hidden)]
    pub async fn identify_again(&self, request: &mut Request) -> Result<AuthUser, AppError> {
        request.extensions_mut().remove::<Identified>();
        self.identify(request).await
    }

    /// As `authenticate`, once for each request.
    async fn identify(&self, request: &mut Request) -> Result<AuthUser, AppError> {
        if let Some(known) = request.extensions().get::<Identified>()
            && Arc::ptr_eq(&known.by, &self.id)
        {
            return Ok(known.user.clone());
        }
        let user = self.authenticate(request.method(), request.headers(), request.extensions()).await?;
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

#[derive(Clone)]
enum Rule {
    User,
    Role(Arc<str>),
    Scope(Arc<str>),
}

/// Lets a request pass if its user may. The `require_` functions of `Auth` make
/// it.
#[derive(Clone)]
pub struct Require {
    auth: Auth,
    rule: Rule,
}

impl<S> Layer<S> for Require {
    type Service = Guarded<S>;

    fn layer(&self, inner: S) -> Guarded<S> {
        Guarded { rule: self.clone(), inner }
    }
}

/// What `Require` makes of a service.
#[derive(Clone)]
pub struct Guarded<S> {
    rule: Require,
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
            let allowed = match &rule.rule {
                Rule::User => Ok(()),
                Rule::Role(role) => user.require_role(role),
                Rule::Scope(scope) => user.require_scope(scope),
            };
            if let Err(error) = allowed {
                return Ok(error.into_response());
            }
            inner.call(request).await
        })
    }
}
