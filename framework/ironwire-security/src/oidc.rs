//! Sign-in at an OpenID Connect provider: authorization code with PKCE,
//! `state` and `nonce`, through the crate `openidconnect`.

use crate::fetch::{FetchError, Http, check_url};
use crate::credentials::AccessToken;
use crate::jwks::{KeyCache, KeySet, Keys};
use crate::jwt::{Algorithm, JwtError};
use crate::logout::{self, SignedOut};
use crate::seal::SessionKey;
use crate::session::{Login, Record, SessionStore, Sessions, UserTokens};
use crate::turns::{Shares, Turns, per_address};
use crate::user::{AuthUser, roles_in};
use http::{HeaderMap, HeaderValue, StatusCode, header};
use ironwire_web::settings::{invalid, list, optional, required};
use ironwire_web::{AppError, Method, PeerAddr, Query, Response, Router, get, post};
use openidconnect::url::{Url, form_urlencoded};
use openidconnect::core::{
    CoreAuthDisplay, CoreAuthPrompt, CoreAuthenticationFlow, CoreClaimName, CoreClaimType, CoreClientAuthMethod,
    CoreErrorResponseType, CoreGenderClaim, CoreGrantType, CoreJsonWebKey, CoreJsonWebKeySet,
    CoreJweContentEncryptionAlgorithm, CoreJweKeyManagementAlgorithm, CoreJwsSigningAlgorithm, CoreResponseMode,
    CoreResponseType, CoreRevocableToken, CoreRevocationErrorResponse, CoreSubjectIdentifierType,
    CoreTokenIntrospectionResponse, CoreTokenType,
};
use openidconnect::{
    AccessTokenHash, AdditionalClaims, AdditionalProviderMetadata, AuthorizationCode, ClaimsVerificationError, Client, ClientId, ClientSecret,
    CsrfToken, DiscoveryError, EmptyExtraTokenFields, EndpointMaybeSet, EndpointNotSet, EndpointSet, IdTokenClaims,
    IdTokenFields, IdTokenVerifier, NonceVerifier, IssuerUrl, Nonce, OAuth2TokenResponse, PkceCodeChallenge, PkceCodeVerifier,
    ProviderMetadata, RedirectUrl, RefreshToken, RequestTokenError, Scope, SignatureVerificationError, StandardErrorResponse, StandardTokenResponse,
    TokenResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tracing::Instrument;

/// The claims that OpenID Connect does not define, such as the roles.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct OtherClaims(Map<String, Value>);

impl AdditionalClaims for OtherClaims {}

/// What else the provider says about itself.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct OtherMetadata {
    end_session_endpoint: Option<String>,
    /// RFC 9207.
    authorization_response_iss_parameter_supported: Option<bool>,
}

impl AdditionalProviderMetadata for OtherMetadata {}

type Metadata = ProviderMetadata<
    OtherMetadata,
    CoreAuthDisplay,
    CoreClientAuthMethod,
    CoreClaimName,
    CoreClaimType,
    CoreGrantType,
    CoreJweContentEncryptionAlgorithm,
    CoreJweKeyManagementAlgorithm,
    CoreJsonWebKey,
    CoreResponseMode,
    CoreResponseType,
    CoreSubjectIdentifierType,
>;

type Tokens = StandardTokenResponse<
    IdTokenFields<
        OtherClaims,
        EmptyExtraTokenFields,
        CoreGenderClaim,
        CoreJweContentEncryptionAlgorithm,
        CoreJwsSigningAlgorithm,
    >,
    CoreTokenType,
>;

type OidcClient = Client<
    OtherClaims,
    CoreAuthDisplay,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    CoreJsonWebKey,
    CoreAuthPrompt,
    StandardErrorResponse<CoreErrorResponseType>,
    Tokens,
    CoreTokenIntrospectionResponse,
    CoreRevocableToken,
    CoreRevocationErrorResponse,
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

/// Which provider to sign in at.
#[derive(Clone)]
pub struct OidcConfig {
    /// What the application calls this provider, in lower case, for the paths
    /// `/login/<name>` and `/backchannel-logout/<name>`. Empty for the only one,
    /// whose paths are `/login` and `/backchannel-logout`.
    pub name: String,
    /// `OIDC_ISSUER`: the provider. Its settings are read from
    /// `/.well-known/openid-configuration` under it.
    pub issuer: String,
    /// `OIDC_CLIENT_ID`: what the provider calls this application.
    pub client_id: String,
    /// `OIDC_CLIENT_SECRET`. `None` for a public client, which has PKCE only.
    pub client_secret: Option<String>,
    /// `OIDC_REDIRECT_URL`: where the provider sends the browser back to, such
    /// as `https://example.com/callback`. Its host is the application's own.
    pub redirect_url: String,
    /// `OIDC_LOGOUT_URL`: a page of this application, such as
    /// `https://example.com/`. With it, `POST /logout` also signs the user out at
    /// the provider, which then sends the browser there. The provider has to know
    /// it. Without it, the user stays signed in at the provider, and the next
    /// `/login` may not even ask them for anything.
    pub logout_url: Option<String>,
    /// `OIDC_SCOPES`: what to ask for besides `openid`. `profile`, `email`.
    pub scopes: Vec<String>,
    /// `OIDC_ALGORITHMS`: how ID tokens may be signed. RS256.
    pub algorithms: Vec<Algorithm>,
    /// `OIDC_ROLES_CLAIM`: the claim of the ID token with the roles. `roles`.
    pub roles_claim: String,
    /// `OIDC_KEEP_TOKENS`: keep the access token and the refresh token of each user,
    /// encrypted, so that `Oidc::access_token` can give out the first and renew it
    /// with the second. `false`. Many providers only give a refresh token if
    /// `scopes` has `offline_access`.
    pub keep_tokens: bool,
    /// `SESSION_SECONDS`: how long a session lasts. 8 hours. A role that the
    /// provider takes away still counts until then.
    pub session_lifetime: Duration,
    /// `SESSION_IDLE_SECONDS`: how long a session lasts that nobody uses, give or
    /// take a tenth. 1 hour; 0 (`None`) is no limit but the one above.
    pub session_idle: Option<Duration>,
    /// `SESSION_KEYS`: what encrypts a sign-in while the browser keeps it. The
    /// first encrypts, and all decrypt. Several instances need the same: to
    /// change the key, add the new one at the end everywhere, then move it to
    /// the front everywhere, then take the old one away after 10 minutes.
    /// Without any, each start makes one of its own.
    pub session_keys: Vec<SessionKey>,
    /// `SIGN_INS_PER_ADDRESS`: how many sign-ins of one IP address, or one /64
    /// network of IPv6, can be with the provider at once. More wait. 4, so that one
    /// client cannot take the places of all others; 0 is no limit.
    ///
    /// **Behind a proxy**, all clients have its address: use 0, which is also what
    /// `MAX_CONNECTIONS_PER_ADDRESS=0` makes of it, and let the proxy limit how
    /// often a client can ask for `/login` and the path of `redirect_url`.
    pub sign_ins_per_address: usize,
    /// How long the keys are kept.
    pub keys: KeyCache,
}

/// Without the secret.
impl fmt::Debug for OidcConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = f.debug_struct("OidcConfig");
        out.field("issuer", &self.issuer).field("client_id", &self.client_id).field("redirect_url", &self.redirect_url);
        out.finish_non_exhaustive()
    }
}

impl OidcConfig {
    pub fn new(
        issuer: impl Into<String>,
        client_id: impl Into<String>,
        client_secret: Option<String>,
        redirect_url: impl Into<String>,
    ) -> OidcConfig {
        OidcConfig {
            name: String::new(),
            issuer: issuer.into(),
            client_id: client_id.into(),
            client_secret,
            redirect_url: redirect_url.into(),
            logout_url: None,
            scopes: vec!["profile".to_string(), "email".to_string()],
            algorithms: vec![Algorithm::RS256],
            roles_claim: "roles".to_string(),
            keep_tokens: false,
            session_lifetime: Duration::from_secs(8 * 3600),
            session_idle: Some(Duration::from_secs(3600)),
            session_keys: Vec::new(),
            sign_ins_per_address: 4,
            keys: KeyCache::default(),
        }
    }

    /// The settings from environment variables; lists have commas.
    pub fn from_env() -> io::Result<OidcConfig> {
        OidcConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// The settings of several providers. `OIDC_PROVIDERS` has their names, with
    /// commas between them. With `google` in it, `OIDC_GOOGLE_ISSUER` takes the
    /// place of `OIDC_ISSUER`, and so on; a `-` in a name is a `_` there. The other
    /// variables count for all.
    pub fn several_from_env() -> io::Result<Vec<OidcConfig>> {
        OidcConfig::several_from_variables(|name| std::env::var(name).ok())
    }

    /// As `several_from_env`, with the variables from somewhere else.
    pub fn several_from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<Vec<OidcConfig>> {
        let names: Option<Vec<String>> = list(&variable, "OIDC_PROVIDERS")?;
        let names = names.ok_or_else(|| invalid("the variable OIDC_PROVIDERS is not set"))?;
        let one = |name: String| {
            let prefix = format!("OIDC_{}_", name.to_ascii_uppercase().replace('-', "_"));
            let its = |it: &str| match it.strip_prefix("OIDC_") {
                Some(rest) => variable(&format!("{prefix}{rest}")),
                None => variable(it),
            };
            let config = OidcConfig::from_variables(its);
            let config = config.map_err(|it| invalid(format!("the provider {name}, whose variables begin with {prefix}: {it}")))?;
            Ok(OidcConfig { name, ..config })
        };
        names.into_iter().map(one).collect()
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<OidcConfig> {
        let new = OidcConfig::new(
            required(&variable, "OIDC_ISSUER")?,
            required(&variable, "OIDC_CLIENT_ID")?,
            optional(&variable, "OIDC_CLIENT_SECRET")?,
            required(&variable, "OIDC_REDIRECT_URL")?,
        );
        Ok(OidcConfig {
            sign_ins_per_address: per_address(&variable, "SIGN_INS_PER_ADDRESS", new.sign_ins_per_address)?,
            logout_url: optional(&variable, "OIDC_LOGOUT_URL")?,
            scopes: list(&variable, "OIDC_SCOPES")?.unwrap_or(new.scopes),
            algorithms: list(&variable, "OIDC_ALGORITHMS")?.unwrap_or(new.algorithms),
            roles_claim: optional(&variable, "OIDC_ROLES_CLAIM")?.unwrap_or(new.roles_claim),
            keep_tokens: optional(&variable, "OIDC_KEEP_TOKENS")?.unwrap_or(new.keep_tokens),
            session_lifetime: optional(&variable, "SESSION_SECONDS")?.map_or(new.session_lifetime, Duration::from_secs),
            session_idle: optional(&variable, "SESSION_IDLE_SECONDS")?
                .map_or(new.session_idle, |it| Some(it).filter(|it| *it > 0).map(Duration::from_secs)),
            session_keys: list(&variable, "SESSION_KEYS")?.unwrap_or_default(),
            ..new
        })
    }
}

/// Signs users in at a provider, or at one of several.
///
/// ```no_run
/// use ironwire_security::{Auth, AuthUser, MemoryStore, Oidc, OidcConfig};
/// use ironwire_web::{Router, get};
///
/// # async fn start() -> std::io::Result<()> {
/// let oidc = Oidc::discover(OidcConfig::from_env()?, MemoryStore::default()).await?;
/// let auth = Auth::new().with_sessions(oidc.sessions());
/// let app = Router::new()
///     .route("/me", get(async |user: AuthUser| user.subject().to_string()))
///     .merge(oidc.routes())
///     .with_state(auth);
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct Oidc {
    providers: Vec<Provider>,
    sessions: Sessions,
    renewals: Renewals,
}

/// Who gets new tokens for which session.
#[derive(Clone, Default)]
struct Renewals {
    /// One request of this instance at a time for each session.
    turns: Arc<Shares<String>>,
    failures: Arc<Mutex<Failures>>,
}

/// When it last failed for a session, and why, so that not each request that waits
/// has to find out by itself.
#[derive(Default)]
struct Failures {
    all: HashMap<String, (Instant, String)>,
    cleaned_at: Option<Instant>,
}

/// How long a failure is that of all requests of a session.
const FAILURE_TIME: Duration = Duration::from_secs(1);

impl Renewals {
    fn note(&self, session: &str, why: &str) {
        let mut failures = self.failures.lock().unwrap_or_else(|it| it.into_inner());
        let now = Instant::now();
        // Now and then, since it looks at all of them. One is good for as long as a
        // request can have waited for it.
        if failures.cleaned_at.is_none_or(|it| now - it > FAILURE_TIME) {
            failures.all.retain(|_, it| now - it.0 < PATIENCE);
            failures.cleaned_at = Some(now);
        }
        failures.all.insert(session.to_string(), (now, why.to_string()));
    }

    /// Why it failed, for a request that came at this time.
    fn failure(&self, session: &str, came_at: Instant) -> Option<String> {
        let failures = self.failures.lock().unwrap_or_else(|it| it.into_inner());
        let (failed_at, why) = failures.all.get(session)?;
        (*failed_at >= came_at || failed_at.elapsed() < FAILURE_TIME).then(|| why.clone())
    }
}

#[derive(Clone)]
struct Provider(Arc<Inner>);

struct Inner {
    config: OidcConfig,
    http: Http,
    client: OidcClient,
    issuer: IssuerUrl,
    /// Whether its answers have to say that they are from it.
    names_itself: bool,
    /// Where it signs users out, if `logout_url` asks for that.
    end_session: Option<Url>,
    keys: Keys,
    sessions: Sessions,
    /// What a sealed sign-in is for: this provider and this client, though
    /// another one or another application may have the same keys.
    purpose: Vec<u8>,
    /// The path of `redirect_url`.
    callback: String,
    tries: Mutex<Tries>,
    /// Places for requests to exchange a code.
    turns: Turns,
}

/// What the sealed ID token of a session is for.
const ID_TOKEN: &[u8] = b"id-token";

/// How often one sign-in can ask the provider about a code. More than once only
/// helps if the provider was away.
const MOST_TRIES: u8 = 5;
/// How many of the last sign-ins to count the tries of.
const MOST_COUNTED: usize = 10_000;
/// How long to wait for another request that renews the same tokens.
const PATIENCE: Duration = Duration::from_secs(15);
/// How long an access token is good if the provider does not say.
const UNKNOWN_END: Duration = Duration::from_secs(300);

/// The longest ID token to send to the provider in a URL when a user signs out.
/// Without it, the provider may ask the user whether they mean it.
const MOST_HINT: usize = 6000;
/// How many requests to exchange a code can be on their way at once.
const MOST_EXCHANGES: usize = 32;

/// How often the last sign-ins have asked the provider about a code. It only
/// protects the provider, so each instance counts for itself, and may forget the
/// oldest: that a state works once is the work of the store.
#[derive(Default)]
struct Tries {
    counts: HashMap<String, u8>,
    order: VecDeque<String>,
}

impl Tries {
    /// Counts one more. False if there were too many.
    fn begin(&mut self, state: &str) -> bool {
        if let Some(count) = self.counts.get_mut(state) {
            *count = count.saturating_add(1);
            return *count <= MOST_TRIES;
        }
        if self.order.len() >= MOST_COUNTED
            && let Some(oldest) = self.order.pop_front()
        {
            self.counts.remove(&oldest);
        }
        self.order.push_back(state.to_string());
        self.counts.insert(state.to_string(), 1);
        true
    }

    /// The provider has said no, so this one gets no more.
    fn end(&mut self, state: &str) {
        if let Some(count) = self.counts.get_mut(state) {
            *count = MOST_TRIES;
        }
    }
}

/// What the provider adds to the redirect URL.
#[derive(Deserialize)]
struct Callback {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    /// RFC 9207.
    iss: Option<String>,
}

#[derive(Deserialize)]
struct LoginQuery {
    return_to: Option<String>,
}

/// Why a sign-in failed, for the log. Nothing in it comes from a token.
#[derive(Debug)]
struct Failed(&'static str);

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Failed {}

fn failed(status: StatusCode, detail: &'static str, cause: &'static str) -> AppError {
    AppError::new(status).with_detail(detail).with_cause(Failed(cause))
}

fn start_again(cause: &'static str) -> AppError {
    failed(StatusCode::BAD_REQUEST, "This sign-in has expired or was already used. Start again.", cause)
}

fn not_trusted(cause: &'static str) -> AppError {
    failed(StatusCode::UNAUTHORIZED, "The sign-in failed.", cause)
}

fn sign_in_again(cause: &'static str) -> AppError {
    failed(StatusCode::UNAUTHORIZED, "Sign in again.", cause)
}

/// The longest path to go to after a sign-in. It has to fit into a cookie.
const MOST_RETURN_TO: usize = 500;

/// Where to go after the sign-in: a path of this application and nothing else,
/// or a link to here could lead to a copy of it elsewhere.
fn local_path(path: Option<String>) -> String {
    let is_local = |it: &String| {
        it.len() <= MOST_RETURN_TO
            && it.starts_with('/')
            // `//host` and, to a browser, `/\host` are other sites.
            && !it[1..].starts_with(['/', '\\'])
            && it.bytes().all(|byte| byte.is_ascii_graphic() && byte != b'\\')
    };
    path.filter(is_local).unwrap_or_else(|| "/".to_string())
}

/// 303, never kept by a cache, and without telling the next page the URL.
fn redirect(to: &str, cookies: impl IntoIterator<Item = HeaderValue>) -> Result<Response, AppError> {
    let mut response = Response::default();
    *response.status_mut() = StatusCode::SEE_OTHER;
    let headers = response.headers_mut();
    headers.insert(header::LOCATION, HeaderValue::try_from(to)?);
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    for cookie in cookies {
        headers.append(header::SET_COOKIE, cookie);
    }
    Ok(response)
}

/// A page that goes on to the provider by itself. A form of a page with `form-action 'self'` may lead to a page of
/// this site, and no redirect from there to another one.
fn go_on_to(url: &Url, cookie: HeaderValue) -> Response {
    let mut to = String::new();
    for it in url.as_str().chars() {
        match it {
            '&' => to.push_str("&amp;"),
            '"' => to.push_str("&quot;"),
            '\'' => to.push_str("&#39;"),
            '<' => to.push_str("&lt;"),
            '>' => to.push_str("&gt;"),
            it => to.push(it),
        }
    }
    let page = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>Signing out</title>\
         <meta http-equiv=\"refresh\" content=\"0;url={to}\"><p><a href=\"{to}\">Go on to sign out</a></p></html>"
    );
    let mut response = Response::new(page.into());
    let headers = response.headers_mut();
    let policy = "default-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
    for (name, value) in [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (header::CONTENT_SECURITY_POLICY, policy),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    headers.append(header::SET_COOKIE, cookie);
    response
}

/// What to keep of new tokens. If there is no new refresh token, the old one
/// stays good.
fn kept_tokens(tokens: &Tokens, old_refresh: Option<String>) -> UserTokens {
    let lifetime = tokens.expires_in().unwrap_or(UNKNOWN_END).min(Duration::from_secs(365 * 24 * 3600));
    let refresh = tokens.refresh_token().map(|it| it.secret().clone()).or(old_refresh);
    UserTokens::new(tokens.access_token().secret().clone(), lifetime, refresh)
}

impl Oidc {
    /// Reads the settings of the provider, so it has to answer now.
    pub async fn discover(config: OidcConfig, store: impl SessionStore) -> io::Result<Oidc> {
        Oidc::discover_all(vec![config], store).await
    }

    /// As `discover`, for several providers, which all have to answer now. A user
    /// is known by the issuer and the subject together, so the same person is
    /// another user at each. How long sessions last and what encrypts them comes
    /// from the first.
    pub async fn discover_all(configs: Vec<OidcConfig>, store: impl SessionStore) -> io::Result<Oidc> {
        let first = configs.first().ok_or_else(|| invalid("a sign-in needs a provider"))?;
        let named = |name: &'static str| move |error: FetchError| invalid(format!("{name}: {error}"));
        // An answer that comes to the wrong one of two providers could be meant to
        // mix them up, so each has a path of its own (RFC 9700, 4.4.2).
        let mut paths = vec!["/".to_string(), "/logout".to_string()];
        let mut origin = None;
        for config in &configs {
            let is_name = config.name.bytes().all(|it| matches!(it, b'a'..=b'z' | b'0'..=b'9' | b'-'));
            if !is_name || (config.name.is_empty() && configs.len() > 1) {
                return Err(invalid("each of several providers needs a name of a-z, 0-9 and -"));
            }
            let url = check_url(&config.redirect_url).map_err(named("the redirect URL"))?;
            let own = [config.path("/login"), config.path("/backchannel-logout"), url.path().to_string()];
            for path in own {
                if paths.contains(&path) {
                    let what = "each provider needs a name and a redirect URL of its own, with a path such as /callback";
                    return Err(invalid(format!("{what}; {path} is there twice")));
                }
                paths.push(path);
            }
            if *origin.get_or_insert_with(|| url.origin()) != url.origin() {
                return Err(invalid("the redirect URLs of the providers are not of the same site"));
            }
        }
        let mut session_keys = first.session_keys.clone();
        if session_keys.is_empty() {
            tracing::info!("SESSION_KEYS is not set: only this instance can finish the sign-ins that it starts");
            session_keys.push(SessionKey::random());
        }
        let url = check_url(&first.redirect_url).map_err(named("the redirect URL"))?;
        let sessions = Sessions::with_keys(store, &session_keys, first.session_lifetime, first.session_idle, &url)?;
        let mut providers = Vec::new();
        for config in configs {
            let name = config.name.clone();
            let provider = Provider::discover(config, sessions.clone()).await;
            providers.push(provider.map_err(|it| match &*name {
                "" => it,
                name => io::Error::new(it.kind(), format!("the provider {name}: {it}")),
            })?);
        }
        Ok(Oidc { providers, sessions, renewals: Renewals::default() })
    }

    /// The sessions that sign-ins start, for `Auth::with_sessions`.
    pub fn sessions(&self) -> Sessions {
        self.sessions.clone()
    }

    /// For each provider, `GET /login`, with an optional `return_to`, a path to go
    /// to afterwards; the path of the redirect URL; and `POST /backchannel-logout`,
    /// where the provider can say that a user has signed out there. For all,
    /// `POST /logout`, which ends the session here, and with
    /// `OidcConfig::logout_url` the one at the provider too.
    pub fn routes<S: Clone + Send + Sync + 'static>(&self) -> Router<S> {
        let oidc = self.clone();
        let logout = move |method: Method, headers: HeaderMap| {
            let oidc = oidc.clone();
            async move { oidc.logout(&method, &headers).await }
        };
        let router = Router::new().route("/logout", post(logout));
        self.providers.iter().fold(router, |router, it| it.routes(router))
    }

    /// The access token of the user who sends this request, to call another service
    /// for them. Needs `OidcConfig::keep_tokens`. Shortly before its end, at most
    /// 30 seconds, it is renewed first, by one request at a time in all instances.
    ///
    /// 401 if nobody is signed in, or if the token has ended and cannot be renewed.
    /// If the provider refuses to renew it, the session ends too, since the
    /// provider no longer stands for this user. If it is away, that is a 503, and
    /// the session goes on.
    pub async fn access_token(&self, method: &Method, headers: &HeaderMap) -> Result<AccessToken, AppError> {
        let session = Sessions::key_of(headers).ok_or_else(|| sign_in_again("there is no session"))?;
        let came_at = Instant::now();
        let unavailable = |why: String| AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause(why);
        let mut turn = None;
        loop {
            let record = self.sessions.record_of(&session).await?;
            let mut record = record.ok_or_else(|| sign_in_again("the session has ended"))?;
            self.sessions.check(method, headers)?;
            let provider = self.providers.iter().find(|it| it.0.config.name == record.provider);
            let provider = provider.ok_or_else(|| sign_in_again("the provider of the session is gone"))?;
            let tokens = self.sessions.tokens_of(&session, &record);
            let tokens = tokens.ok_or_else(|| sign_in_again("the session has no tokens"))?;
            if tokens.is_new() || (tokens.refresh.is_none() && tokens.is_good()) {
                return Ok(AccessToken(tokens.access.into()));
            }
            if tokens.refresh.is_none() {
                return Err(sign_in_again("the access token has ended, and there is no refresh token"));
            }
            if let Some(why) = self.renewals.failure(&session, came_at) {
                return if tokens.is_good() { Ok(AccessToken(tokens.access.into())) } else { Err(unavailable(why)) };
            }
            if turn.is_none() {
                turn = if tokens.is_good() {
                    match self.renewals.turns.try_enter(session.clone(), 1) {
                        // Somebody is at it, and this one is good until then.
                        None => return Ok(AccessToken(tokens.access.into())),
                        it => it,
                    }
                } else {
                    let turn = tokio::time::timeout(PATIENCE, self.renewals.turns.enter(session.clone(), 1)).await;
                    Some(turn.map_err(|_| unavailable("the tokens are being renewed".to_string()))?)
                };
                // Whoever was first may have done it.
                continue;
            }
            if self.sessions.begin_renewal(&session).await? {
                // In a task of its own: once the provider has given out new tokens,
                // the old ones may be worth nothing, so they have to be kept even
                // if the client hangs up.
                let (provider, session, renewals) = (provider.clone(), session.clone(), self.renewals.clone());
                let renewal = async move {
                    let _turn = turn;
                    let renewed = provider.renew(&session, &mut record, tokens, &renewals).await;
                    provider.0.sessions.end_renewal(&session).await;
                    renewed
                };
                return tokio::spawn(renewal.in_current_span()).await.map_err(AppError::internal)?;
            }
            // Another instance is at it.
            if tokens.is_good() {
                return Ok(AccessToken(tokens.access.into()));
            }
            if came_at.elapsed() > PATIENCE {
                return Err(unavailable("the tokens are being renewed".to_string()));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn logout(&self, method: &Method, headers: &HeaderMap) -> Result<Response, AppError> {
        let (cookie, record) = self.sessions.end(method, headers).await?;
        let record = record.as_ref();
        let provider = record.and_then(|it| self.providers.iter().find(|one| one.0.config.name == it.provider));
        let to = provider.zip(record).and_then(|(provider, record)| provider.logout_url(record));
        match to {
            Some(url) => Ok(go_on_to(&url, cookie)),
            None => redirect("/", [cookie]),
        }
    }
}

impl OidcConfig {
    /// A path of this provider.
    fn path(&self, path: &str) -> String {
        if self.name.is_empty() { path.to_string() } else { format!("{path}/{}", self.name) }
    }
}

impl Provider {
    async fn discover(config: OidcConfig, sessions: Sessions) -> io::Result<Provider> {
        if config.client_id.is_empty() || config.algorithms.is_empty() {
            return Err(invalid("a sign-in needs a client ID and an algorithm"));
        }
        let named = |name: &'static str| move |error: FetchError| invalid(format!("{name}: {error}"));
        check_url(&config.issuer).map_err(named("the issuer"))?;
        let redirect_url = check_url(&config.redirect_url).map_err(named("the redirect URL"))?;
        let callback = redirect_url.path().to_string();
        if let Some(url) = &config.logout_url
            && check_url(url).map_err(named("the logout URL"))?.origin() != redirect_url.origin()
        {
            return Err(invalid("the logout URL and the redirect URL are not of the same site"));
        }
        let purpose = serde_json::to_vec(&("login", &config.issuer, &config.client_id, &config.redirect_url))?;
        let http = Http::new()?;
        let issuer = IssuerUrl::new(config.issuer.clone()).map_err(io::Error::other)?;
        // This also checks that it is about this very issuer.
        let metadata = Metadata::discover_async(issuer.clone(), &http);
        let metadata = metadata.await.map_err(|error| {
            let why = match error {
                DiscoveryError::Request(error) => error.to_string(),
                DiscoveryError::Validation(_) => "they are for another issuer than this one".to_string(),
                _ => "the answer is not valid".to_string(),
            };
            io::Error::other(format!("cannot read the settings of the provider: {why}"))
        })?;
        check_url(metadata.authorization_endpoint().as_str()).map_err(named("the authorization endpoint"))?;
        if metadata.token_endpoint().is_none() {
            return Err(io::Error::other("the provider has no token endpoint"));
        }
        let other = metadata.additional_metadata();
        let names_itself = other.authorization_response_iss_parameter_supported == Some(true);
        let end_session = match (&config.logout_url, &other.end_session_endpoint) {
            (None, _) => None,
            (Some(_), Some(url)) => Some(check_url(url).map_err(named("the logout endpoint"))?),
            (Some(_), None) => {
                return Err(invalid("there is a logout URL, but the provider has no end_session_endpoint"));
            }
        };
        let jwks = check_url(metadata.jwks_uri().as_str()).map_err(named("the JWKS URL"))?;
        let keys = Keys::new(http.clone(), jwks, config.algorithms.clone(), config.keys);

        let secret = config.client_secret.clone().map(ClientSecret::new);
        let redirect = RedirectUrl::new(config.redirect_url.clone()).map_err(io::Error::other)?;
        let client = Client::from_provider_metadata(metadata, ClientId::new(config.client_id.clone()), secret)
            .set_redirect_uri(redirect);
        let turns = Turns::new(MOST_EXCHANGES, config.sign_ins_per_address);
        Ok(Provider(Arc::new(Inner {
            config,
            http,
            client,
            issuer,
            names_itself,
            end_session,
            keys,
            sessions,
            purpose,
            callback,
            tries: Mutex::default(),
            turns,
        })))
    }

    fn routes<S: Clone + Send + Sync + 'static>(&self, router: Router<S>) -> Router<S> {
        let (login, callback, logout) = (self.clone(), self.clone(), self.clone());
        let login = move |Query(query): Query<LoginQuery>| {
            let oidc = login.clone();
            async move { oidc.login(query).await }
        };
        let finish = move |peer: Result<PeerAddr, AppError>, headers: HeaderMap, query: Result<Query<Callback>, AppError>| {
            let oidc = callback.clone();
            async move {
                let answer = match query {
                    Ok(Query(query)) => oidc.callback(query, &headers, peer.ok()).await,
                    Err(error) => Err(error),
                };
                answer.map_err(|it| {
                    // If the provider or the store is away, the browser can load
                    // this page again. After anything else, this sign-in is over.
                    if it.status() == StatusCode::SERVICE_UNAVAILABLE {
                        return it;
                    }
                    it.with_header(header::SET_COOKIE, Sessions::forget_login())
                })
            }
        };
        let logout = move |body: String| {
            let provider = logout.clone();
            async move {
                let answer = provider.signed_out(&body).await;
                let answer = answer.map(|()| ([(header::CACHE_CONTROL, "no-store")], ()));
                answer.map_err(|it| it.with_header(header::CACHE_CONTROL, HeaderValue::from_static("no-store")))
            }
        };
        let config = &self.0.config;
        router
            .route(&config.path("/login"), get(login))
            .route(&self.0.callback, get(finish))
            .route(&config.path("/backchannel-logout"), post(logout))
    }

    /// Where the provider signs out the user of this session.
    fn logout_url(&self, record: &Record) -> Option<Url> {
        let config = &self.0.config;
        let mut url = self.0.end_session.clone()?;
        let hint = record.id_token.as_ref().and_then(|it| self.0.sessions.open(ID_TOKEN, it));
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("client_id", &config.client_id);
            query.append_pair("post_logout_redirect_uri", config.logout_url.as_ref()?);
            if let Some(token) = hint {
                query.append_pair("id_token_hint", &token);
            }
        }
        Some(url)
    }

    /// The provider says that somebody has signed out there.
    async fn signed_out(&self, body: &str) -> Result<(), AppError> {
        let bad = |why: &'static str| failed(StatusCode::BAD_REQUEST, "The logout token is not valid.", why);
        let mut tokens = form_urlencoded::parse(body.as_bytes()).filter(|it| it.0 == "logout_token");
        let (Some((_, token)), None) = (tokens.next(), tokens.next()) else { return Err(bad("there is not one token")) };
        let issuer = self.0.issuer.as_str();
        let read = logout::read(&self.0.keys, issuer, &self.0.config.client_id, &token).await;
        let SignedOut { session, subject, token, left } = read.map_err(|error| match error {
            JwtError::NoKeys(_) => AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause(error),
            error => bad("the provider would not send this").with_cause(error),
        })?;
        let sessions = &self.0.sessions;
        let mut count = 0;
        if let Some(id) = &session {
            count += sessions.end_provider_session(issuer, id).await?;
        }
        if let Some(subject) = subject {
            count += sessions.end_user_once(issuer, &subject, session.is_some(), &token, left).await?;
        }
        tracing::info!(sessions = count, "signed out by the provider");
        Ok(())
    }

    async fn login(&self, query: LoginQuery) -> Result<Response, AppError> {
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let request = self.0.client.authorize_url(
            CoreAuthenticationFlow::AuthorizationCode,
            || CsrfToken::new_random_len(32),
            || Nonce::new_random_len(32),
        );
        let scopes = self.0.config.scopes.iter().cloned().map(Scope::new);
        let (url, state, nonce) = request.add_scopes(scopes).set_pkce_challenge(challenge).url();
        let login = Login {
            state: state.into_secret(),
            nonce: nonce.secret().clone(),
            pkce_verifier: verifier.into_secret(),
            return_to: local_path(query.return_to),
        };
        redirect(url.as_str(), [self.0.sessions.start_login(&self.0.purpose, &login)?])
    }

    async fn callback(
        &self,
        query: Callback,
        headers: &HeaderMap,
        peer: Option<PeerAddr>,
    ) -> Result<Response, AppError> {
        let login = self.0.sessions.login(&self.0.purpose, headers);
        let (login, expires) = login.ok_or_else(|| start_again("the browser has no sign-in to finish"))?;
        // `CsrfToken` compares in constant time.
        if query.state.map(CsrfToken::new) != Some(CsrfToken::new(login.state.clone())) {
            return Err(start_again("the state is missing or is another one"));
        }
        match &query.iss {
            Some(issuer) if issuer != self.0.issuer.as_str() => {
                return Err(not_trusted("the answer is from another issuer"));
            }
            None if self.0.names_itself => return Err(not_trusted("the answer does not say which issuer it is from")),
            _ => {}
        }
        if let Some(error) = query.error {
            let is_denied = error == "access_denied";
            let cause = if is_denied { "access was denied at the provider" } else { "the provider sent an error" };
            return Err(not_trusted(cause));
        }
        let code = query.code.ok_or_else(|| not_trusted("the provider sent no code"))?;
        let turn = self.0.turns.wait(peer, PATIENCE).await.ok_or_else(|| {
            AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause("too many sign-ins at once")
        })?;
        if !self.tries().begin(&login.state) {
            return Err(start_again("the provider was asked too often about this sign-in"));
        }
        // From here on, only the first with this state goes on.
        if !self.0.sessions.use_login(&login.state, expires).await? {
            return Err(start_again("the state was already used"));
        }
        // Anybody can come here with a code that they made up. The store only
        // keeps the state if the provider took the code, so that this does not
        // fill it. In a task of its own, since a client that hangs up would
        // stop it before the end.
        let (oidc, state) = (self.clone(), login.state);
        let exchange = async move {
            let tokens = oidc.exchange(code, login.pkce_verifier).await;
            if let Err(error) = &tokens {
                if error.status() != StatusCode::SERVICE_UNAVAILABLE {
                    oidc.tries().end(&state);
                }
                oidc.0.sessions.release_login(&state).await;
            }
            drop(turn);
            tokens
        };
        let tokens = tokio::spawn(exchange.in_current_span()).await.map_err(AppError::internal)??;
        let user = self.user(&tokens, Some(Nonce::new(login.nonce))).await?;
        let provider_session = user.claim::<String>("sid").filter(|it| !it.is_empty());
        let id_token = tokens.id_token().map(|it| it.to_string());
        let id_token = id_token.filter(|it| self.0.end_session.is_some() && it.len() <= MOST_HINT);
        let id_token = id_token.map(|it| self.0.sessions.seal(ID_TOKEN, it.as_bytes())).transpose()?;
        let kept = self.0.config.keep_tokens.then(|| kept_tokens(&tokens, None));
        let mut record = Record { user, provider: self.0.config.name.clone(), id_token, tokens: None, ends: None };
        let session = self.0.sessions.start(&mut record, kept.as_ref(), provider_session.as_deref(), headers).await?;
        let session = session.ok_or_else(|| start_again("the provider has ended this sign-in meanwhile"))?;
        let user = &record.user;
        tracing::info!(subject = user.subject(), "signed in");
        redirect(&login.return_to, [session, Sessions::forget_login()])
    }

    fn tries(&self) -> MutexGuard<'_, Tries> {
        self.0.tries.lock().unwrap_or_else(|it| it.into_inner())
    }

    async fn exchange(&self, code: String, verifier: String) -> Result<Tokens, AppError> {
        let request = self.0.client.exchange_code(AuthorizationCode::new(code))?;
        let request = request.set_pkce_verifier(PkceCodeVerifier::new(verifier));
        request.request_async(&self.0.http).await.map_err(|error| match error {
            RequestTokenError::ServerResponse(_) => not_trusted("the provider refused the code"),
            RequestTokenError::Request(error) => AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause(error),
            _ => not_trusted("the provider sent no valid tokens"),
        })
    }

    /// Gets new tokens for a session, and what the provider now says about its user.
    async fn renew(
        &self,
        session: &str,
        record: &mut Record,
        old: UserTokens,
        renewals: &Renewals,
    ) -> Result<AccessToken, AppError> {
        let sessions = &self.0.sessions;
        // Since it was read, another instance may have renewed them and be done.
        let Some(newer) = sessions.record_to_renew(session).await? else {
            return Err(sign_in_again("the session has ended"));
        };
        *record = newer;
        let old = sessions.tokens_of(session, record).unwrap_or(old);
        if old.is_new() {
            return Ok(AccessToken(old.access.into()));
        }
        let refresh = RefreshToken::new(old.refresh.clone().unwrap_or_default());
        let request = self.0.client.exchange_refresh_token(&refresh)?;
        let tokens = match request.request_async(&self.0.http).await {
            Ok(tokens) => tokens,
            Err(RequestTokenError::ServerResponse(error)) if *error.error() == CoreErrorResponseType::InvalidGrant => {
                sessions.end_session(session).await?;
                return Err(sign_in_again("the provider refused to renew the tokens"));
            }
            Err(error) => {
                let why = match error {
                    RequestTokenError::Request(error) => error.to_string(),
                    RequestTokenError::ServerResponse(_) => "it does not let this client renew them".to_string(),
                    _ => "it sent no valid tokens".to_string(),
                };
                tracing::warn!(cause = why, "the tokens of a user could not be renewed");
                renewals.note(session, &why);
                if old.is_good() {
                    return Ok(AccessToken(old.access.into()));
                }
                return Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause(why));
            }
        };
        let new = kept_tokens(&tokens, old.refresh);
        // An ID token is not needed here. If there is one, it has to be about the
        // same user, whose roles may have changed.
        if tokens.id_token().is_some() {
            match self.user(&tokens, None).await {
                Ok(user) if user.subject() == record.user.subject() => record.user = user,
                Err(error) if error.status() == StatusCode::SERVICE_UNAVAILABLE => {
                    // Without its keys nobody can say; but these tokens must not be
                    // lost, since the old ones may be worth nothing.
                    tracing::warn!("what the provider says about a user could not be checked");
                }
                _ => {
                    sessions.end_session(session).await?;
                    return Err(sign_in_again("the new ID token is not valid, or is about another user"));
                }
            }
        }
        if !sessions.renew(session, record, &new).await? {
            return Err(sign_in_again("the session has ended"));
        }
        Ok(AccessToken(new.access.into()))
    }

    /// The user of an ID token. Without a nonce, it is one that came for a refresh
    /// token, over the connection to the provider.
    async fn user(&self, tokens: &Tokens, nonce: Option<Nonce>) -> Result<AuthUser, AppError> {
        let no_keys = |error| AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause(error);
        let set = self.0.keys.current().await.map_err(no_keys)?;
        let claims = match self.claims(tokens, nonce.as_ref(), &set) {
            // Perhaps the provider has new keys.
            Err(ClaimsVerificationError::SignatureVerification(SignatureVerificationError::NoMatchingKey)) => {
                match self.0.keys.newer_than(&set).await {
                    Some(set) => self.claims(tokens, nonce.as_ref(), &set),
                    None => return Err(not_trusted("the ID token names an unknown key")),
                }
            }
            it => it,
        };
        let claims = claims.map_err(|error| {
            not_trusted(match error {
                ClaimsVerificationError::Expired(_) => "the ID token has expired, or is from the future",
                ClaimsVerificationError::InvalidAudience(_) => "the ID token is for another client",
                ClaimsVerificationError::InvalidIssuer(_) => "the ID token has another issuer",
                ClaimsVerificationError::InvalidNonce(_) => "the nonce of the ID token is missing or is another one",
                ClaimsVerificationError::SignatureVerification(_) => "the signature of the ID token is not valid",
                _ => "the ID token is not valid",
            })
        })?;
        let subject = claims.subject().to_string();
        if subject.is_empty() {
            return Err(not_trusted("the ID token has no subject"));
        }
        let Value::Object(mut claims) = serde_json::to_value(&claims)? else {
            return Err(AppError::internal("the claims are no object"));
        };
        // They have done their work, and are no business of a store.
        for name in ["nonce", "at_hash", "c_hash"] {
            claims.remove(name);
        }
        let roles = roles_in(&claims, &self.0.config.roles_claim);
        Ok(AuthUser::new(self.0.issuer.to_string(), subject, roles).with_claims(claims))
    }

    fn claims(
        &self,
        tokens: &Tokens,
        nonce: Option<&Nonce>,
        set: &KeySet,
    ) -> Result<IdTokenClaims<OtherClaims, CoreGenderClaim>, ClaimsVerificationError> {
        let other = |what: &str| ClaimsVerificationError::Other(what.to_string());
        let token = tokens.id_token().ok_or_else(|| other("no ID token"))?;
        let keys: CoreJsonWebKeySet = serde_json::from_slice(&set.text).map_err(|_| other("no keys"))?;
        let config = &self.0.config;
        // As a public client even with a secret: this way, nothing is ever
        // checked with the secret as an HMAC key.
        let verifier =
            IdTokenVerifier::new_public_client(ClientId::new(config.client_id.clone()), self.0.issuer.clone(), keys)
                .set_allowed_algs(config.algorithms.iter().map(|it| it.for_sign_in()))
                .set_issue_time_verifier_fn(|time| {
                    let limit = std::time::SystemTime::now() + Duration::from_secs(60);
                    if std::time::SystemTime::from(time) > limit { Err("in the future".to_string()) } else { Ok(()) }
                });
        let claims = token.claims(&verifier, |its: Option<&Nonce>| match nonce {
            Some(nonce) => nonce.verify(its),
            None => Ok(()),
        })?;
        // The access token has to be the one that the ID token was made with.
        if let Some(expected) = claims.access_token_hash() {
            let signature = ClaimsVerificationError::SignatureVerification;
            let algorithm = token.signing_alg().map_err(signature)?;
            let key = token.signing_key(&verifier).map_err(signature)?;
            let actual = AccessTokenHash::from_token(tokens.access_token(), algorithm, key);
            if actual.map_err(|_| other("no hash"))? != *expected {
                return Err(other("another access token"));
            }
        }
        Ok(claims.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tries_are_counted_and_forgotten() {
        let mut tries = Tries::default();
        for count in 1..=MOST_TRIES + 2 {
            assert_eq!(tries.begin("a"), count <= MOST_TRIES, "{count}");
        }
        assert!(tries.begin("b"));
        tries.end("b");
        assert!(!tries.begin("b"));
        for count in 0..3 * MOST_COUNTED {
            assert!(tries.begin(&count.to_string()));
        }
        assert_eq!((tries.counts.len(), tries.order.len()), (MOST_COUNTED, MOST_COUNTED));
    }

    #[test]
    fn only_local_paths() {
        let to = |it: &str| local_path(Some(it.to_string()));
        for good in ["/", "/items", "/items?page=2&q=a//b", "/a/b#c"] {
            assert_eq!(to(good), good);
        }
        let elsewhere = ["//evil.example", "/\\evil.example", "https://evil.example"];
        for bad in elsewhere.into_iter().chain(["", "items", "/a\r\nb", "/a b", "/é"]) {
            assert_eq!(to(bad), "/", "{bad:?}");
        }
        assert_eq!(local_path(None), "/");
        let longest = format!("/{}", "a".repeat(MOST_RETURN_TO - 1));
        assert_eq!(to(&longest), longest);
        assert_eq!(to(&format!("{longest}a")), "/");
    }
}
