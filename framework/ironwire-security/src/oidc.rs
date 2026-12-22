//! Sign-in at an OpenID Connect provider: authorization code with PKCE,
//! `state` and `nonce`, through the crate `openidconnect`.

use crate::fetch::{FetchError, Http, check_url};
use crate::jwks::{KeyCache, KeySet, Keys};
use crate::jwt::Algorithm;
use crate::seal::SessionKey;
use crate::session::{Login, SessionStore, Sessions};
use crate::user::{AuthUser, roles_in};
use http::{HeaderMap, HeaderValue, StatusCode, header};
use ironwire_web::settings::{invalid, list, optional, required};
use ironwire_web::{AppError, Method, PeerAddr, Query, Response, Router, get, post};
use openidconnect::core::{
    CoreAuthDisplay, CoreAuthPrompt, CoreAuthenticationFlow, CoreErrorResponseType, CoreGenderClaim, CoreJsonWebKey,
    CoreJsonWebKeySet, CoreJweContentEncryptionAlgorithm, CoreJwsSigningAlgorithm, CoreProviderMetadata,
    CoreRevocableToken, CoreRevocationErrorResponse, CoreTokenIntrospectionResponse, CoreTokenType,
};
use openidconnect::{
    AccessTokenHash, AdditionalClaims, AuthorizationCode, ClaimsVerificationError, Client, ClientId, ClientSecret,
    CsrfToken, DiscoveryError, EmptyExtraTokenFields, EndpointMaybeSet, EndpointNotSet, EndpointSet, IdTokenClaims,
    IdTokenFields, IdTokenVerifier, IssuerUrl, Nonce, OAuth2TokenResponse, PkceCodeChallenge, PkceCodeVerifier,
    RedirectUrl, RequestTokenError, Scope, SignatureVerificationError, StandardErrorResponse, StandardTokenResponse,
    TokenResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tracing::Instrument;

/// The claims that OpenID Connect does not define, such as the roles.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct OtherClaims(Map<String, Value>);

impl AdditionalClaims for OtherClaims {}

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

type Provider = Client<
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
    /// `OIDC_SCOPES`: what to ask for besides `openid`. `profile`, `email`.
    pub scopes: Vec<String>,
    /// `OIDC_ALGORITHMS`: how ID tokens may be signed. RS256.
    pub algorithms: Vec<Algorithm>,
    /// `OIDC_ROLES_CLAIM`: the claim of the ID token with the roles. `roles`.
    pub roles_claim: String,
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
            issuer: issuer.into(),
            client_id: client_id.into(),
            client_secret,
            redirect_url: redirect_url.into(),
            scopes: vec!["profile".to_string(), "email".to_string()],
            algorithms: vec![Algorithm::RS256],
            roles_claim: "roles".to_string(),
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

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<OidcConfig> {
        let new = OidcConfig::new(
            required(&variable, "OIDC_ISSUER")?,
            required(&variable, "OIDC_CLIENT_ID")?,
            optional(&variable, "OIDC_CLIENT_SECRET")?,
            required(&variable, "OIDC_REDIRECT_URL")?,
        );
        // The same is true of both: whether clients have addresses of their own.
        let is_behind_proxy = optional::<usize>(&variable, "MAX_CONNECTIONS_PER_ADDRESS")? == Some(0);
        let sign_ins = if is_behind_proxy { 0 } else { new.sign_ins_per_address };
        Ok(OidcConfig {
            sign_ins_per_address: optional(&variable, "SIGN_INS_PER_ADDRESS")?.unwrap_or(sign_ins),
            scopes: list(&variable, "OIDC_SCOPES")?.unwrap_or(new.scopes),
            algorithms: list(&variable, "OIDC_ALGORITHMS")?.unwrap_or(new.algorithms),
            roles_claim: optional(&variable, "OIDC_ROLES_CLAIM")?.unwrap_or(new.roles_claim),
            session_lifetime: optional(&variable, "SESSION_SECONDS")?.map_or(new.session_lifetime, Duration::from_secs),
            session_idle: optional(&variable, "SESSION_IDLE_SECONDS")?
                .map_or(new.session_idle, |it| Some(it).filter(|it| *it > 0).map(Duration::from_secs)),
            session_keys: list(&variable, "SESSION_KEYS")?.unwrap_or_default(),
            ..new
        })
    }
}

/// Signs users in at a provider.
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
pub struct Oidc(Arc<Inner>);

struct Inner {
    config: OidcConfig,
    http: Http,
    provider: Provider,
    issuer: IssuerUrl,
    keys: Keys,
    sessions: Sessions,
    /// The path of `redirect_url`.
    callback: String,
    tries: Mutex<Tries>,
    /// Places for requests to exchange a code, and how many each address has.
    exchanges: Arc<Semaphore>,
    shares: Arc<Shares>,
}

/// How often one sign-in can ask the provider about a code. More than once only
/// helps if the provider was away.
const MOST_TRIES: u8 = 5;
/// How many of the last sign-ins to count the tries of.
const MOST_COUNTED: usize = 10_000;
/// How many requests to exchange a code can be on their way at once, and how
/// long one more waits for its turn.
const MOST_EXCHANGES: usize = 32;
const TURN: Duration = Duration::from_secs(5);

/// The places of each address that has a sign-in on its way, with how many of
/// its sign-ins there are, those that wait among them.
#[derive(Default)]
struct Shares(Mutex<HashMap<IpAddr, (Arc<Semaphore>, usize)>>);

/// One of these sign-ins, until it is dropped.
struct Share {
    shares: Arc<Shares>,
    address: IpAddr,
    place: Option<OwnedSemaphorePermit>,
}

impl Shares {
    /// Waits for one of the `limit` places of an address.
    async fn enter(self: &Arc<Shares>, address: IpAddr, limit: usize) -> Share {
        let places = {
            let mut all = self.0.lock().unwrap_or_else(|it| it.into_inner());
            let (places, count) = all.entry(address).or_insert_with(|| (Arc::new(Semaphore::new(limit)), 0));
            *count += 1;
            places.clone()
        };
        // Before it waits, so that one who gives up is no longer counted.
        let mut share = Share { shares: self.clone(), address, place: None };
        share.place = places.acquire_owned().await.ok();
        share
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        let mut all = self.shares.0.lock().unwrap_or_else(|it| it.into_inner());
        if let Some((_, count)) = all.get_mut(&self.address) {
            *count -= 1;
            if *count == 0 {
                all.remove(&self.address);
            }
        }
    }
}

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

impl Oidc {
    /// Reads the settings of the provider, so it has to answer now.
    pub async fn discover(config: OidcConfig, store: impl SessionStore) -> io::Result<Oidc> {
        if config.client_id.is_empty() || config.algorithms.is_empty() {
            return Err(invalid("a sign-in needs a client ID and an algorithm"));
        }
        let named = |name: &'static str| move |error: FetchError| invalid(format!("{name}: {error}"));
        check_url(&config.issuer).map_err(named("the issuer"))?;
        let redirect_url = check_url(&config.redirect_url).map_err(named("the redirect URL"))?;
        let callback = redirect_url.path().to_string();
        if ["/", "/login", "/logout"].contains(&&*callback) {
            return Err(invalid("the redirect URL needs a path of its own, such as /callback"));
        }
        let mut session_keys = config.session_keys.clone();
        if session_keys.is_empty() {
            tracing::info!("SESSION_KEYS is not set: only this instance can finish the sign-ins that it starts");
            session_keys.push(SessionKey::random());
        }
        let purpose = serde_json::to_vec(&("login", &config.issuer, &config.client_id, &config.redirect_url))?;
        let sessions = Sessions::new(store, &session_keys, purpose, config.session_lifetime, config.session_idle, &redirect_url)?;

        let http = Http::new()?;
        let issuer = IssuerUrl::new(config.issuer.clone()).map_err(io::Error::other)?;
        // This also checks that it is about this very issuer.
        let metadata = CoreProviderMetadata::discover_async(issuer.clone(), &http);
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
        let jwks = check_url(metadata.jwks_uri().as_str()).map_err(named("the JWKS URL"))?;
        let keys = Keys::new(http.clone(), jwks, config.algorithms.clone(), config.keys);

        let secret = config.client_secret.clone().map(ClientSecret::new);
        let redirect = RedirectUrl::new(config.redirect_url.clone()).map_err(io::Error::other)?;
        let provider = Client::from_provider_metadata(metadata, ClientId::new(config.client_id.clone()), secret)
            .set_redirect_uri(redirect);
        Ok(Oidc(Arc::new(Inner {
            config,
            http,
            provider,
            issuer,
            keys,
            sessions,
            callback,
            tries: Mutex::default(),
            exchanges: Arc::new(Semaphore::new(MOST_EXCHANGES)),
            shares: Arc::default(),
        })))
    }

    /// The sessions that sign-ins start, for `Auth::with_sessions`.
    pub fn sessions(&self) -> Sessions {
        self.0.sessions.clone()
    }

    /// `GET /login`, with an optional `return_to`, a path to go to afterwards;
    /// the path of the redirect URL; and `POST /logout`, which ends the session
    /// here, not the one at the provider.
    pub fn routes<S: Clone + Send + Sync + 'static>(&self) -> Router<S> {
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
        let logout = move |method: Method, headers: HeaderMap| {
            let oidc = logout.clone();
            async move { redirect("/", [oidc.0.sessions.end(&method, &headers).await?]) }
        };
        Router::new()
            .route("/login", get(login))
            .route(&self.0.callback, get(finish))
            .route("/logout", post(logout))
    }

    async fn login(&self, query: LoginQuery) -> Result<Response, AppError> {
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let request = self.0.provider.authorize_url(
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
        redirect(url.as_str(), [self.0.sessions.start_login(&login)?])
    }

    /// A place among the requests to the provider, for as long as it is kept.
    async fn turn(&self, peer: Option<PeerAddr>) -> Result<impl Send + 'static, AppError> {
        let limit = self.0.config.sign_ins_per_address;
        let wait = async {
            // First its own, so that one address has few in the queue of all.
            let share = match peer {
                Some(peer) if limit > 0 => Some(self.0.shares.enter(peer.network(), limit).await),
                _ => None,
            };
            (self.0.exchanges.clone().acquire_owned().await, share)
        };
        let turn = tokio::time::timeout(TURN, wait).await;
        turn.map_err(|_| AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause("too many sign-ins at once"))
    }

    async fn callback(
        &self,
        query: Callback,
        headers: &HeaderMap,
        peer: Option<PeerAddr>,
    ) -> Result<Response, AppError> {
        let login = self.0.sessions.login(headers);
        let (login, expires) = login.ok_or_else(|| start_again("the browser has no sign-in to finish"))?;
        // `CsrfToken` compares in constant time.
        if query.state.map(CsrfToken::new) != Some(CsrfToken::new(login.state.clone())) {
            return Err(start_again("the state is missing or is another one"));
        }
        if query.iss.is_some_and(|it| it != self.0.issuer.as_str()) {
            return Err(not_trusted("the answer is from another issuer"));
        }
        if let Some(error) = query.error {
            let is_denied = error == "access_denied";
            let cause = if is_denied { "access was denied at the provider" } else { "the provider sent an error" };
            return Err(not_trusted(cause));
        }
        let code = query.code.ok_or_else(|| not_trusted("the provider sent no code"))?;
        let turn = self.turn(peer).await?;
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
        let user = self.user(&tokens, Nonce::new(login.nonce)).await?;
        let session = self.0.sessions.start(&user, headers).await?;
        tracing::info!(subject = user.subject(), "signed in");
        redirect(&login.return_to, [session, Sessions::forget_login()])
    }

    fn tries(&self) -> MutexGuard<'_, Tries> {
        self.0.tries.lock().unwrap_or_else(|it| it.into_inner())
    }

    async fn exchange(&self, code: String, verifier: String) -> Result<Tokens, AppError> {
        let request = self.0.provider.exchange_code(AuthorizationCode::new(code))?;
        let request = request.set_pkce_verifier(PkceCodeVerifier::new(verifier));
        request.request_async(&self.0.http).await.map_err(|error| match error {
            RequestTokenError::ServerResponse(_) => not_trusted("the provider refused the code"),
            RequestTokenError::Request(error) => AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause(error),
            _ => not_trusted("the provider sent no valid tokens"),
        })
    }

    async fn user(&self, tokens: &Tokens, nonce: Nonce) -> Result<AuthUser, AppError> {
        let no_keys = |error| AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause(error);
        let set = self.0.keys.current().await.map_err(no_keys)?;
        let claims = match self.claims(tokens, &nonce, &set) {
            // Perhaps the provider has new keys.
            Err(ClaimsVerificationError::SignatureVerification(SignatureVerificationError::NoMatchingKey)) => {
                match self.0.keys.newer_than(&set).await {
                    Some(set) => self.claims(tokens, &nonce, &set),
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
        nonce: &Nonce,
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
        let claims = token.claims(&verifier, nonce)?;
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

    #[tokio::test]
    async fn an_address_has_its_places() {
        let shares = Arc::new(Shares::default());
        let [one, two] = ["192.0.2.1", "192.0.2.2"].map(|it| it.parse().unwrap());
        let soon = Duration::from_millis(20);
        let all = [shares.enter(one, 2).await, shares.enter(one, 2).await];
        // Those that give up leave nothing behind.
        for _ in 0..3 {
            assert!(tokio::time::timeout(soon, shares.enter(one, 2)).await.is_err());
        }
        assert_eq!(shares.0.lock().unwrap()[&one].1, 2);
        drop(shares.enter(two, 2).await);
        let [first, second] = all;
        drop(first);
        let third = tokio::time::timeout(soon, shares.enter(one, 2)).await.unwrap();
        assert!(tokio::time::timeout(soon, shares.enter(one, 2)).await.is_err());
        drop((second, third));
        assert!(shares.0.lock().unwrap().is_empty());
    }

    #[test]
    fn no_places_of_addresses_behind_a_proxy() {
        let read = |more: &[(&str, &str)]| {
            let given = [
                ("OIDC_ISSUER", "https://id.example"),
                ("OIDC_CLIENT_ID", "web"),
                ("OIDC_REDIRECT_URL", "https://app.example/callback"),
            ];
            let all: HashMap<&str, &str> = given.iter().chain(more).copied().collect();
            OidcConfig::from_variables(|name| all.get(name).map(|it| it.to_string())).unwrap().sign_ins_per_address
        };
        assert_eq!(read(&[]), 4);
        assert_eq!(read(&[("MAX_CONNECTIONS_PER_ADDRESS", "50")]), 4);
        assert_eq!(read(&[("MAX_CONNECTIONS_PER_ADDRESS", "0")]), 0);
        assert_eq!(read(&[("MAX_CONNECTIONS_PER_ADDRESS", "0"), ("SIGN_INS_PER_ADDRESS", "9")]), 9);
    }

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
