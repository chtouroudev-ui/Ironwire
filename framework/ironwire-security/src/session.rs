//! Sessions of signed-in users. The browser only has a random ID, in a cookie;
//! the rest stays here, so a sign-out really ends it.

use crate::fetch::LONGEST;
use crate::seal::{Seals, SessionKey};
use crate::user::AuthUser;
use cookie::{Cookie, SameSite};
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use ironwire_web::settings::{invalid, optional, required};
use ironwire_web::{AppError, BoxError};
use openidconnect::CsrfToken;
use reqwest::Url;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt::Write;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// With `__Host-`, a browser only takes the cookie from this very host, over
/// HTTPS, and not from a subdomain.
const SESSION: &str = "__Host-session";
const LOGIN: &str = "__Host-login";
/// The longest cookie that browsers have to accept.
const MOST_COOKIE: usize = 4096;

/// How long somebody may take to sign in at the provider.
const LOGIN_TIME: Duration = Duration::from_secs(600);

/// How long a finished sign-in is remembered after its end, since an instance
/// whose clock is behind still takes its cookie.
#[cfg(any(feature = "postgres", feature = "redis"))]
pub(crate) const CLOCKS: Duration = Duration::from_secs(300);

/// The result of a store.
pub type Stored<'a, T> = Pin<Box<dyn Future<Output = Result<T, BoxError>> + Send + 'a>>;

/// Where sessions are kept, and which sign-ins were finished.
///
/// A sign-in that is not finished is not in it, however many there are: the
/// browser has it, encrypted, in a cookie.
///
/// A key is a hash of what is in the cookie, so what a store holds lets nobody
/// in. Several instances of an application need a store that they share, such
/// as a table of their database.
pub trait SessionStore: Send + Sync + 'static {
    fn save(&self, session: NewSession) -> Stored<'_, ()>;

    /// The value, unless the session has ended: nothing else checks that. With a
    /// time to be idle, this is a use, from which that time begins again; to write
    /// less, a store can note it only after a tenth of that time.
    ///
    /// It also finds a key that `use_once` noted, with any value.
    fn load<'a>(&'a self, key: &'a str, idle: Option<Duration>) -> Stored<'a, Option<String>>;

    /// Forgets a key, whether it is there or not.
    fn remove<'a>(&'a self, key: &'a str) -> Stored<'a, ()>;

    /// Puts another value in the place of the one of a session. False if there is
    /// no such session any more: this never brings one back, nor does it change
    /// when it ends.
    fn replace<'a>(&'a self, key: &'a str, value: String) -> Stored<'a, bool>;

    /// Ends all sessions with this `NewSession::user`, or with this
    /// `NewSession::provider_session`, and says how many there were. No text is
    /// both.
    fn remove_all<'a>(&'a self, whose: &'a str) -> Stored<'a, u64>;

    /// Notes that a key was used, for this long. True if it was not noted
    /// before: of several calls at once, for one only. In SQL, `INSERT ... ON
    /// CONFLICT DO NOTHING` says how many rows it added.
    ///
    /// An error if there is no room: never forget a key to make room, or it
    /// could be used again.
    fn use_once(&self, key: String, lifetime: Duration) -> Stored<'_, bool>;
}

/// What a store has to keep of a session.
#[derive(Clone)]
pub struct NewSession {
    /// A hash of the ID that the browser has.
    pub key: String,
    /// A hash of the issuer and the subject, the same for all sessions of a user.
    pub user: String,
    /// A hash of the issuer and of its session; of the user, if it did not say which.
    pub provider_session: Option<String>,
    /// The user: what `AuthUser` has, and the tokens of the provider, encrypted, if
    /// they are kept. As JSON.
    pub value: String,
    /// When it ends, used or not.
    pub lifetime: Duration,
    /// When it ends if nobody uses it.
    pub idle: Option<Duration>,
}

/// Keeps sessions in memory: for one instance, until it stops.
pub struct MemoryStore {
    capacity: usize,
    /// Finished sign-ins, and sessions. One must not take the place of the
    /// other.
    maps: [Mutex<Entries>; 2],
}

#[derive(Default)]
struct Entries {
    values: HashMap<String, Entry>,
    /// When the expired ones were last thrown out.
    cleaned_at: Option<Instant>,
}

struct Entry {
    user: Option<String>,
    provider_session: Option<String>,
    value: String,
    expires_at: Instant,
    /// The end if nobody uses it again.
    ends_at: Instant,
}

impl MemoryStore {
    /// Room for this many sessions, and as many sign-ins in 10 minutes. Once it
    /// is full, new ones are refused.
    pub fn new(capacity: usize) -> MemoryStore {
        MemoryStore { capacity, maps: Default::default() }
    }

    fn entries(&self, key: &str) -> MutexGuard<'_, Entries> {
        let map = &self.maps[usize::from(key.starts_with("session:"))];
        map.lock().unwrap_or_else(|it| it.into_inner())
    }
}

impl Entries {
    fn insert(&mut self, capacity: usize, key: String, entry: Entry) -> Result<(), BoxError> {
        // At most once a second, since it looks at all of them.
        let is_full = self.values.len() >= capacity;
        if is_full && self.cleaned_at.is_none_or(|it| it.elapsed() > Duration::from_secs(1)) {
            let now = Instant::now();
            self.values.retain(|_, it| it.ends_at > now);
            self.cleaned_at = Some(now);
        }
        if self.values.len() >= capacity {
            return Err("the store of sessions is full".into());
        }
        self.values.insert(key, entry);
        Ok(())
    }
}

/// 100,000 sessions.
impl Default for MemoryStore {
    fn default() -> MemoryStore {
        MemoryStore::new(100_000)
    }
}

impl SessionStore for MemoryStore {
    fn save(&self, session: NewSession) -> Stored<'_, ()> {
        Box::pin(async move {
            let NewSession { key, user, provider_session, value, lifetime, idle } = session;
            let now = Instant::now();
            let ends_at = now + idle.map_or(lifetime, |it| it.min(lifetime));
            let entry = Entry { user: Some(user), provider_session, value, expires_at: now + lifetime, ends_at };
            self.entries(&key).insert(self.capacity, key, entry)
        })
    }

    fn load<'a>(&'a self, key: &'a str, idle: Option<Duration>) -> Stored<'a, Option<String>> {
        Box::pin(async move {
            let now = Instant::now();
            let mut entries = self.entries(key);
            let Some(entry) = entries.values.get_mut(key).filter(|it| it.ends_at > now) else { return Ok(None) };
            entry.ends_at = idle.map_or(entry.expires_at, |it| entry.expires_at.min(now + it));
            Ok(Some(entry.value.clone()))
        })
    }

    fn remove<'a>(&'a self, key: &'a str) -> Stored<'a, ()> {
        Box::pin(async move {
            self.entries(key).values.remove(key);
            Ok(())
        })
    }

    fn replace<'a>(&'a self, key: &'a str, value: String) -> Stored<'a, bool> {
        Box::pin(async move {
            let now = Instant::now();
            let mut entries = self.entries(key);
            let Some(entry) = entries.values.get_mut(key).filter(|it| it.ends_at > now) else { return Ok(false) };
            entry.value = value;
            Ok(true)
        })
    }

    fn remove_all<'a>(&'a self, whose: &'a str) -> Stored<'a, u64> {
        Box::pin(async move {
            let now = Instant::now();
            let mut count = 0;
            self.entries("session:").values.retain(|_, it| {
                let is_theirs = [&it.user, &it.provider_session].iter().any(|it| it.as_deref() == Some(whose));
                count += u64::from(is_theirs && it.ends_at > now);
                !is_theirs
            });
            Ok(count)
        })
    }

    fn use_once(&self, key: String, lifetime: Duration) -> Stored<'_, bool> {
        Box::pin(async move {
            let mut entries = self.entries(&key);
            let now = Instant::now();
            if entries.values.get(&key).is_some_and(|it| it.ends_at > now) {
                return Ok(false);
            }
            let ends_at = now + lifetime;
            let entry =
                Entry { user: None, provider_session: None, value: String::new(), expires_at: ends_at, ends_at };
            entries.insert(self.capacity, key, entry)?;
            Ok(true)
        })
    }
}

/// A value with its end.
#[derive(Serialize, Deserialize)]
struct Dated<T> {
    expires: u64,
    value: T,
}

/// What has to be remembered between the start of a sign-in and its end. The
/// browser has it, sealed.
#[derive(Serialize, Deserialize)]
pub(crate) struct Login {
    pub state: String,
    pub nonce: String,
    pub pkce_verifier: String,
    pub return_to: String,
}

/// What a session has to know.
#[derive(Serialize, Deserialize)]
pub(crate) struct Record {
    pub user: AuthUser,
    /// The `OidcConfig::name` of where the user has signed in.
    pub provider: String,
    /// The ID token, sealed, for the sign-out at the provider.
    pub id_token: Option<String>,
    /// A `UserTokens`, sealed for this session only.
    #[serde(default)]
    pub tokens: Option<String>,
    /// When the session ends if it is used all the time, in seconds since 1970.
    #[serde(default)]
    pub ends: Option<u64>,
}

/// The tokens with which the application calls others for a user.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct UserTokens {
    pub access: String,
    /// When the access token ends, in seconds since 1970.
    pub expires: u64,
    /// From when on to get a new one. Before its end, so that it does not end on
    /// its way.
    pub renew: u64,
    pub refresh: Option<String>,
}

impl UserTokens {
    pub fn new(access: String, lifetime: Duration, refresh: Option<String>) -> UserTokens {
        let expires = seconds(SystemTime::now() + lifetime);
        let early = (lifetime / 3).min(Duration::from_secs(30)).as_secs();
        UserTokens { access, expires, renew: expires.saturating_sub(early), refresh }
    }

    pub fn is_good(&self) -> bool {
        self.expires > seconds(SystemTime::now())
    }

    pub fn is_new(&self) -> bool {
        self.renew > seconds(SystemTime::now())
    }
}

/// How long one instance has the right to renew the tokens of a session: as long as
/// that can take, so that no other one uses the same refresh token, and no longer,
/// since an instance that is killed does not give it back.
///
/// It reads the session, asks for new tokens, waits for the keys that another
/// request reads and then for its own, and writes the session.
const RENEWING: Duration =
    Duration::from_secs(READING_TIME.as_secs() + 3 * LONGEST.as_secs() + KEEPING_TIME.as_secs());
/// How long the session can take to read once more.
const READING_TIME: Duration = Duration::from_secs(5);
/// How long to wait before each new try to keep new tokens, and for all of them.
const KEEPING: [Duration; 4] = [
    Duration::from_millis(100),
    Duration::from_millis(400),
    Duration::from_millis(1000),
    Duration::from_millis(2000),
];
const KEEPING_TIME: Duration = Duration::from_secs(10);


/// The settings of `Sessions::new`.
#[derive(Clone, Debug)]
pub struct SessionConfig {
    /// `APP_URL`: where browsers find the application, such as `https://example.com`. A
    /// request from another site does nothing with a session.
    pub url: String,
    /// `SESSION_SECONDS`: how long a session lasts. 8 hours. A role that somebody loses
    /// still counts until then.
    pub lifetime: Duration,
    /// `SESSION_IDLE_SECONDS`: how long a session lasts that nobody uses, give or take a
    /// tenth. 1 hour; 0 (`None`) is no limit but the one above.
    pub idle: Option<Duration>,
}

impl SessionConfig {
    pub fn new(url: impl Into<String>) -> SessionConfig {
        let hour = Duration::from_secs(3600);
        SessionConfig { url: url.into(), lifetime: 8 * hour, idle: Some(hour) }
    }

    /// The settings from environment variables. `APP_URL` has to be set.
    pub fn from_env() -> io::Result<SessionConfig> {
        SessionConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<SessionConfig> {
        let new = SessionConfig::new(required(&variable, "APP_URL")?);
        Ok(SessionConfig {
            lifetime: optional(&variable, "SESSION_SECONDS")?.map_or(new.lifetime, Duration::from_secs),
            idle: optional(&variable, "SESSION_IDLE_SECONDS")?
                .map_or(new.idle, |it| Some(it).filter(|it| *it > 0).map(Duration::from_secs)),
            ..new
        })
    }
}

/// The provider of a session that `Sessions::begin` started. No provider can have this name.
const NO_PROVIDER: &str = ".";

/// The sessions of an application. `Oidc::sessions` has them, and `Sessions::new` makes
/// those of an application that knows its users in another way.
#[derive(Clone)]
pub struct Sessions(Arc<Inner>);

struct Inner {
    store: Box<dyn SessionStore>,
    seals: Seals,
    /// How long a session lasts, used or not.
    lifetime: Duration,
    /// How long it lasts if nobody uses it.
    idle: Option<Duration>,
    /// Where the pages of the application come from: `https://example.com`.
    origin: String,
}

fn seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |it| it.as_secs())
}

fn key(kind: &str, id: &str) -> String {
    let mut key = format!("{kind}:");
    for byte in Sha256::digest(id.as_bytes()) {
        let _ = write!(key, "{byte:02x}");
    }
    key
}

fn pair_key(kind: &str, issuer: &str, id: &str) -> String {
    // As a list, so that no other pair has the same text.
    key(kind, &json!([issuer, id]).to_string())
}

fn user_key(issuer: &str, subject: &str) -> String {
    pair_key("user", issuer, subject)
}

fn failed(error: BoxError) -> AppError {
    AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause(error)
}

pub fn cookie_of(headers: &HeaderMap, name: &str) -> Option<String> {
    let lines = headers.get_all(header::COOKIE).iter().filter_map(|it| it.to_str().ok());
    let mut cookies = lines.flat_map(|it| Cookie::split_parse(it.to_string())).filter_map(Result::ok);
    cookies.find(|it| it.name() == name && !it.value().is_empty()).map(|it| it.value().to_string())
}

fn cookie(name: &'static str, value: &str, lifetime: Duration) -> HeaderValue {
    // `Lax`, since the browser comes back from another site when it signs in:
    // `Strict` would leave the cookies out then.
    let mut cookie = Cookie::new(name, value);
    cookie.set_http_only(true);
    cookie.set_secure(true);
    cookie.set_same_site(SameSite::Lax);
    cookie.set_path("/");
    cookie.set_max_age(cookie::time::Duration::seconds(lifetime.as_secs().try_into().unwrap_or(i64::MAX)));
    HeaderValue::try_from(cookie.to_string()).expect("the names and the IDs are ASCII")
}

impl Sessions {
    /// Sessions for users whom the application itself knows, such as those of a directory:
    /// `begin` starts one, and `finish` ends it.
    pub fn new(store: impl SessionStore, config: &SessionConfig) -> io::Result<Sessions> {
        let url = Url::parse(&config.url).ok().filter(|it| it.has_host() && ["http", "https"].contains(&it.scheme()));
        let url = url.ok_or_else(|| invalid("APP_URL must be the address of the application, with https://"))?;
        // Nothing is sealed here.
        Sessions::with_keys(store, &[SessionKey::random()], config.lifetime, config.idle, &url)
    }

    /// Starts a session for a user **who has just proven who they are**, and returns the
    /// cookie for `Set-Cookie`. The one that the browser had ends.
    ///
    /// The request must not be a GET, and is refused with a 403 if a page of another site
    /// sent it: it could sign a visitor in as somebody else.
    pub async fn begin(&self, method: &Method, headers: &HeaderMap, user: AuthUser) -> Result<HeaderValue, AppError> {
        if method.is_safe() {
            return Err(AppError::internal("a session must not begin with a GET"));
        }
        self.check_origin(method, headers)?;
        let mut record = Record { user, provider: NO_PROVIDER.to_string(), id_token: None, tokens: None, ends: None };
        let cookie = self.start(&mut record, None, None, headers).await?;
        cookie.ok_or_else(|| AppError::internal("the session has ended already"))
    }

    /// Ends the session of a request, and returns the cookie that makes the browser forget
    /// it. Not for one that began at a provider: `Oidc::routes` has a path for that.
    pub async fn finish(&self, method: &Method, headers: &HeaderMap) -> Result<HeaderValue, AppError> {
        if method.is_safe() {
            return Err(AppError::internal("a session must not end with a GET"));
        }
        self.end(method, headers).await.map(|it| it.0)
    }

    pub(crate) fn with_keys(
        store: impl SessionStore,
        keys: &[SessionKey],
        lifetime: Duration,
        idle: Option<Duration>,
        url: &Url,
    ) -> io::Result<Sessions> {
        if lifetime.is_zero() || idle.is_some_and(|it| it.is_zero()) {
            return Err(invalid("a session cannot last 0 seconds"));
        }
        let origin = url.origin().ascii_serialization();
        let seals = Seals::new(keys);
        Ok(Sessions(Arc::new(Inner { store: Box::new(store), seals, lifetime, idle, origin })))
    }

    fn read<T: DeserializeOwned>(text: &[u8]) -> Option<Dated<T>> {
        let dated: Dated<T> = serde_json::from_slice(text).ok()?;
        (dated.expires > seconds(SystemTime::now())).then_some(dated)
    }

    /// Encrypts something. It can only be opened for the same purpose.
    pub(crate) fn seal(&self, purpose: &[u8], text: &[u8]) -> Result<String, AppError> {
        self.0.seals.seal(purpose, text).ok_or_else(|| AppError::internal("a value could not be sealed"))
    }

    /// `None` too if the key is no longer there.
    pub(crate) fn open(&self, purpose: &[u8], sealed: &str) -> Option<String> {
        String::from_utf8(self.0.seals.open(purpose, sealed)?).ok()
    }

    /// The cookie with a sign-in that has started, for this purpose: the provider
    /// and the client, so that no other one can end it.
    pub(crate) fn start_login(&self, purpose: &[u8], login: &Login) -> Result<HeaderValue, AppError> {
        let expires = seconds(SystemTime::now() + LOGIN_TIME);
        let text = serde_json::to_vec(&Dated { expires, value: login })?;
        Ok(cookie(LOGIN, &self.seal(purpose, &text)?, LOGIN_TIME))
    }

    /// The sign-in that this browser has started, and when it expires. This
    /// does not use it up: `use_login` does.
    pub(crate) fn login(&self, purpose: &[u8], headers: &HeaderMap) -> Option<(Login, SystemTime)> {
        let sealed = cookie_of(headers, LOGIN).filter(|it| it.len() <= MOST_COOKIE)?;
        let text = self.0.seals.open(purpose, &sealed)?;
        let dated = Sessions::read(&text)?;
        Some((dated.value, UNIX_EPOCH + Duration::from_secs(dated.expires)))
    }

    /// Whether this is the first time that a sign-in goes on. The store only
    /// has those that got this far.
    pub(crate) async fn use_login(&self, state: &str, expires: SystemTime) -> Result<bool, AppError> {
        let lifetime = expires.duration_since(SystemTime::now()).unwrap_or_default();
        self.0.store.use_once(key("login", state), lifetime).await.map_err(failed)
    }

    /// Gives back the room of a sign-in that came to nothing.
    pub(crate) async fn release_login(&self, state: &str) {
        if let Err(error) = self.0.store.remove(&key("login", state)).await {
            tracing::warn!(error = %error, "cannot forget a sign-in that failed");
        }
    }

    pub(crate) fn forget_login() -> HeaderValue {
        cookie(LOGIN, "", Duration::ZERO)
    }

    /// Starts a session, always with a new ID, so that nobody can choose it
    /// before, and ends the one that the browser had.
    /// `None` if the provider has ended its own session (`sid`) meanwhile.
    pub(crate) async fn start(
        &self,
        record: &mut Record,
        tokens: Option<&UserTokens>,
        provider_session: Option<&str>,
        headers: &HeaderMap,
    ) -> Result<Option<HeaderValue>, AppError> {
        // 256 bits of it are random.
        let id = CsrfToken::new_random_len(32).into_secret();
        let key_of_it = key("session", &id);
        record.tokens = tokens.map(|it| self.seal_tokens(&key_of_it, it)).transpose()?;
        record.ends = Some(seconds(SystemTime::now() + self.0.lifetime));
        let user = &record.user;
        let session = NewSession {
            key: key_of_it.clone(),
            user: user_key(user.issuer(), user.subject()),
            provider_session: Some(match provider_session {
                Some(it) => pair_key("provider", user.issuer(), it),
                None => pair_key("nameless", user.issuer(), user.subject()),
            }),
            value: serde_json::to_string(record)?,
            lifetime: self.0.lifetime,
            idle: self.0.idle,
        };
        self.0.store.save(session).await.map_err(failed)?;
        // `end_provider_session` notes the end first and then looks for sessions,
        // so either it finds this one or this finds the note.
        if let Some(it) = provider_session {
            let ended = self.0.store.load(&pair_key("ended", user.issuer(), it), None).await.map_err(failed)?;
            if ended.is_some() {
                self.0.store.remove(&key_of_it).await.map_err(failed)?;
                return Ok(None);
            }
        }
        self.remove(headers).await?;
        Ok(Some(cookie(SESSION, &id, self.0.lifetime)))
    }

    async fn remove(&self, headers: &HeaderMap) -> Result<(), AppError> {
        if let Some(id) = cookie_of(headers, SESSION) {
            self.0.store.remove(&key("session", &id)).await.map_err(failed)?;
        }
        Ok(())
    }

    /// Ends the session, and returns the cookie that makes the browser forget,
    /// and what there was.
    pub(crate) async fn end(
        &self,
        method: &Method,
        headers: &HeaderMap,
    ) -> Result<(HeaderValue, Option<Record>), AppError> {
        self.check_origin(method, headers)?;
        let record = self.record(headers).await?;
        self.remove(headers).await?;
        Ok((cookie(SESSION, "", Duration::ZERO), record))
    }

    /// Ends the sessions that began with this one of the provider, also one that
    /// is about to begin.
    pub(crate) async fn end_provider_session(&self, issuer: &str, id: &str) -> Result<u64, AppError> {
        let noted = self.0.store.use_once(pair_key("ended", issuer, id), LOGIN_TIME).await;
        let count = self.0.store.remove_all(&pair_key("provider", issuer, id)).await.map_err(failed)?;
        noted.map(|_| count).map_err(failed)
    }

    /// As `end_all`, but once for each token that says so: it could come again
    /// after the user has signed in again. If only one session of the provider ends,
    /// this ends those of which it did not say to which of its own they belong.
    pub(crate) async fn end_user_once(
        &self,
        issuer: &str,
        subject: &str,
        only_nameless: bool,
        token: &str,
        left: Duration,
    ) -> Result<u64, AppError> {
        let note = pair_key("logout", issuer, token);
        if !self.0.store.use_once(note.clone(), left).await.map_err(failed)? {
            return Ok(0);
        }
        let kind = if only_nameless { "nameless" } else { "user" };
        let ended = self.0.store.remove_all(&pair_key(kind, issuer, subject)).await.map_err(failed);
        if ended.is_err() {
            // The provider can try again.
            let _ = self.0.store.remove(&note).await;
        }
        ended
    }

    /// Ends all sessions of a user, on every device and in every instance that
    /// shares the store, and says how many there were: when an account is closed,
    /// or loses a role. `AuthUser` has the issuer and the subject.
    ///
    /// It does not stop somebody who is signing in at this moment, or who does so
    /// later: that is up to the provider. An access token is no session.
    pub async fn end_all(&self, issuer: &str, subject: &str) -> Result<u64, AppError> {
        self.0.store.remove_all(&user_key(issuer, subject)).await.map_err(failed)
    }

    pub(crate) async fn user(&self, method: &Method, headers: &HeaderMap) -> Result<Option<AuthUser>, AppError> {
        let record = self.record(headers).await?;
        if record.is_some() {
            self.check_origin(method, headers)?;
        }
        Ok(record.map(|it| {
            let ends = it.ends.and_then(|it| UNIX_EPOCH.checked_add(Duration::from_secs(it)));
            it.user.with_expires(ends)
        }))
    }

    fn seal_tokens(&self, key: &str, tokens: &UserTokens) -> Result<String, AppError> {
        self.seal(format!("tokens {key}").as_bytes(), &serde_json::to_vec(tokens)?)
    }

    /// The tokens of a session. `None` too if they were sealed with a key that is
    /// gone, or for another session.
    pub(crate) fn tokens_of(&self, key: &str, record: &Record) -> Option<UserTokens> {
        let text = self.open(format!("tokens {key}").as_bytes(), record.tokens.as_ref()?)?;
        serde_json::from_str(&text).ok()
    }

    /// Whether this is the only one, of all instances, that renews the tokens of a
    /// session now. `end_renewal` gives that back.
    pub(crate) async fn begin_renewal(&self, session: &str) -> Result<bool, AppError> {
        self.0.store.use_once(format!("renewal:{session}"), RENEWING).await.map_err(failed)
    }

    pub(crate) async fn end_renewal(&self, session: &str) {
        if let Err(error) = self.0.store.remove(&format!("renewal:{session}")).await {
            tracing::warn!(error = %error, "the tokens of a session cannot be renewed again for a moment");
        }
    }

    /// Keeps the new tokens. False if the session has ended meanwhile. If the store
    /// fails, it tries again for a moment: the old ones may be worth nothing.
    pub(crate) async fn renew(
        &self,
        session: &str,
        record: &mut Record,
        tokens: &UserTokens,
    ) -> Result<bool, AppError> {
        record.tokens = Some(self.seal_tokens(session, tokens)?);
        let value = serde_json::to_string(record)?;
        let keep = async {
            for pause in KEEPING {
                match self.0.store.replace(session, value.clone()).await {
                    Ok(is_there) => return Ok(is_there),
                    Err(error) => tracing::warn!(error = %error, "the new tokens of a session are not kept yet"),
                }
                tokio::time::sleep(pause).await;
            }
            self.0.store.replace(session, value.clone()).await.map_err(failed)
        };
        let late = |_| failed("the store took too long to keep the new tokens of a session".into());
        tokio::time::timeout(KEEPING_TIME, keep).await.map_err(late)?
    }

    /// `record_of`, for who has the right to renew it.
    pub(crate) async fn record_to_renew(&self, session: &str) -> Result<Option<Record>, AppError> {
        let late = |_| failed("the store took too long to read a session".into());
        tokio::time::timeout(READING_TIME, self.record_of(session)).await.map_err(late)?
    }

    pub(crate) async fn end_session(&self, session: &str) -> Result<(), AppError> {
        self.0.store.remove(session).await.map_err(failed)
    }

    /// The check of `Auth`, for others who use the session of a request.
    pub(crate) fn check(&self, method: &Method, headers: &HeaderMap) -> Result<(), AppError> {
        self.check_origin(method, headers)
    }

    async fn record(&self, headers: &HeaderMap) -> Result<Option<Record>, AppError> {
        match Sessions::key_of(headers) {
            Some(key) => self.record_of(&key).await,
            None => Ok(None),
        }
    }

    /// The key of the session that the browser names, if it is there or not.
    pub(crate) fn key_of(headers: &HeaderMap) -> Option<String> {
        cookie_of(headers, SESSION).map(|id| key("session", &id))
    }

    pub(crate) async fn record_of(&self, key: &str) -> Result<Option<Record>, AppError> {
        let text = self.0.store.load(key, self.0.idle).await.map_err(failed)?;
        // One of another version of the application is as good as none.
        Ok(text.and_then(|it| serde_json::from_str(&it).ok()))
    }

    /// 403 for a request that changes something and that a page of another site
    /// sends with the cookie of this one. `SameSite` stops most of them; this
    /// also stops those of a sibling subdomain, and of old browsers. A request
    /// with neither header is not from a browser.
    fn check_origin(&self, method: &Method, headers: &HeaderMap) -> Result<(), AppError> {
        if [Method::GET, Method::HEAD, Method::OPTIONS].contains(method) {
            return Ok(());
        }
        let text = |name| headers.get(name).map(|it| it.to_str().unwrap_or("?"));
        let is_ours = match (text("origin"), text("sec-fetch-site")) {
            (Some(origin), _) => origin == self.0.origin,
            (None, Some(site)) => ["same-origin", "none"].contains(&site),
            (None, None) => true,
        };
        if is_ours {
            return Ok(());
        }
        Err(AppError::new(StatusCode::FORBIDDEN).with_detail("The request comes from another site."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sign_in_expires() {
        let url = Url::parse("https://app.example/callback").unwrap();
        let hour = Duration::from_secs(3600);
        let sessions =
            Sessions::with_keys(MemoryStore::default(), &[SessionKey::random()], hour, None, &url).unwrap();
        let headers = |sealed: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::COOKIE, HeaderValue::try_from(format!("{LOGIN}={sealed}")).unwrap());
            headers
        };
        let login = || Login {
            state: "state".to_string(),
            nonce: "nonce".to_string(),
            pkce_verifier: "verifier".to_string(),
            return_to: "/".to_string(),
        };
        let now = seconds(SystemTime::now());
        for (expires, is_good) in [(now + 60, true), (now - 1, false), (0, false)] {
            let text = serde_json::to_vec(&Dated { expires, value: login() }).unwrap();
            let sealed = sessions.0.seals.seal(b"login", &text).unwrap();
            assert_eq!(sessions.login(b"login", &headers(&sealed)).is_some(), is_good, "{expires}");
            assert!(sessions.login(b"other", &headers(&sealed)).is_none());
        }
        // One that no browser would keep, though it is sealed as it should be.
        let long = Dated { expires: now + 60, value: Login { return_to: "/".repeat(4000), ..login() } };
        let long = sessions.0.seals.seal(b"login", &serde_json::to_vec(&long).unwrap()).unwrap();
        assert!(sessions.login(b"login", &headers(&long)).is_none());
        let cookie = sessions.start_login(b"login", &login()).unwrap();
        let cookie = Cookie::parse(cookie.to_str().unwrap().to_string()).unwrap();
        let expires = seconds(sessions.login(b"login", &headers(cookie.value())).unwrap().1);
        assert!((now + 600..now + 610).contains(&expires), "{expires}");
    }
}
