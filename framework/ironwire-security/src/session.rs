//! Sessions of signed-in users. The browser only has a random ID, in a cookie;
//! the rest stays here, so a sign-out really ends it.

use crate::seal::{Seals, SessionKey};
use crate::user::AuthUser;
use cookie::{Cookie, SameSite};
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use ironwire_web::settings::invalid;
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

/// How long somebody may take to sign in at the provider.
const LOGIN_TIME: Duration = Duration::from_secs(600);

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
    fn load<'a>(&'a self, key: &'a str, idle: Option<Duration>) -> Stored<'a, Option<String>>;

    /// Forgets a key, whether it is there or not.
    fn remove<'a>(&'a self, key: &'a str) -> Stored<'a, ()>;

    /// Ends all sessions of a `NewSession::user`, and says how many there were.
    fn remove_user<'a>(&'a self, user: &'a str) -> Stored<'a, u64>;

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
    /// The user: what `AuthUser` has, as JSON.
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
        let map = &self.maps[usize::from(!key.starts_with("login:"))];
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
            let NewSession { key, user, value, lifetime, idle } = session;
            let now = Instant::now();
            let ends_at = now + idle.map_or(lifetime, |it| it.min(lifetime));
            let entry = Entry { user: Some(user), value, expires_at: now + lifetime, ends_at };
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

    fn remove_user<'a>(&'a self, user: &'a str) -> Stored<'a, u64> {
        Box::pin(async move {
            let now = Instant::now();
            let mut count = 0;
            self.entries("session:").values.retain(|_, it| {
                let is_theirs = it.user.as_deref() == Some(user);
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
            entries.insert(self.capacity, key, Entry { user: None, value: String::new(), expires_at: ends_at, ends_at })?;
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

/// The sessions of an application. `Oidc::sessions` has them.
#[derive(Clone)]
pub struct Sessions(Arc<Inner>);

struct Inner {
    store: Box<dyn SessionStore>,
    seals: Seals,
    /// What a sealed sign-in is for: this provider and this client, though
    /// another application may have the same keys.
    purpose: Vec<u8>,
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

fn user_key(issuer: &str, subject: &str) -> String {
    // As a list, so that no other pair has the same text.
    key("user", &json!([issuer, subject]).to_string())
}

fn failed(error: BoxError) -> AppError {
    AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause(error)
}

fn cookie_of(headers: &HeaderMap, name: &str) -> Option<String> {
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
    pub(crate) fn new(
        store: impl SessionStore,
        keys: &[SessionKey],
        purpose: Vec<u8>,
        lifetime: Duration,
        idle: Option<Duration>,
        url: &Url,
    ) -> io::Result<Sessions> {
        if lifetime.is_zero() || idle.is_some_and(|it| it.is_zero()) {
            return Err(invalid("a session cannot last 0 seconds"));
        }
        let origin = url.origin().ascii_serialization();
        let seals = Seals::new(keys);
        Ok(Sessions(Arc::new(Inner { store: Box::new(store), seals, purpose, lifetime, idle, origin })))
    }

    fn read<T: DeserializeOwned>(text: &[u8]) -> Option<Dated<T>> {
        let dated: Dated<T> = serde_json::from_slice(text).ok()?;
        (dated.expires > seconds(SystemTime::now())).then_some(dated)
    }

    /// The cookie with a sign-in that has started.
    pub(crate) fn start_login(&self, login: &Login) -> Result<HeaderValue, AppError> {
        let expires = seconds(SystemTime::now() + LOGIN_TIME);
        let text = serde_json::to_vec(&Dated { expires, value: login })?;
        let sealed = self.0.seals.seal(&self.0.purpose, &text);
        let sealed = sealed.ok_or_else(|| AppError::internal("a sign-in could not be sealed"))?;
        Ok(cookie(LOGIN, &sealed, LOGIN_TIME))
    }

    /// The sign-in that this browser has started, and when it expires. This
    /// does not use it up: `use_login` does.
    pub(crate) fn login(&self, headers: &HeaderMap) -> Option<(Login, SystemTime)> {
        let text = self.0.seals.open(&self.0.purpose, &cookie_of(headers, LOGIN)?)?;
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
    pub(crate) async fn start(&self, user: &AuthUser, headers: &HeaderMap) -> Result<HeaderValue, AppError> {
        // 256 bits of it are random.
        let id = CsrfToken::new_random_len(32).into_secret();
        let session = NewSession {
            key: key("session", &id),
            user: user_key(user.issuer(), user.subject()),
            value: serde_json::to_string(user)?,
            lifetime: self.0.lifetime,
            idle: self.0.idle,
        };
        self.0.store.save(session).await.map_err(failed)?;
        self.remove(headers).await?;
        Ok(cookie(SESSION, &id, self.0.lifetime))
    }

    async fn remove(&self, headers: &HeaderMap) -> Result<(), AppError> {
        if let Some(id) = cookie_of(headers, SESSION) {
            self.0.store.remove(&key("session", &id)).await.map_err(failed)?;
        }
        Ok(())
    }

    /// Ends the session, and returns the cookie that makes the browser forget.
    pub(crate) async fn end(&self, method: &Method, headers: &HeaderMap) -> Result<HeaderValue, AppError> {
        self.check_origin(method, headers)?;
        self.remove(headers).await?;
        Ok(cookie(SESSION, "", Duration::ZERO))
    }

    /// Ends all sessions of a user, on every device and in every instance that
    /// shares the store, and says how many there were: when an account is closed,
    /// or loses a role. `AuthUser` has the issuer and the subject.
    ///
    /// It does not stop somebody who is signing in at this moment, or who does so
    /// later: that is up to the provider. An access token is no session.
    pub async fn end_all(&self, issuer: &str, subject: &str) -> Result<u64, AppError> {
        self.0.store.remove_user(&user_key(issuer, subject)).await.map_err(failed)
    }

    pub(crate) async fn user(&self, method: &Method, headers: &HeaderMap) -> Result<Option<AuthUser>, AppError> {
        let Some(id) = cookie_of(headers, SESSION) else { return Ok(None) };
        let text = self.0.store.load(&key("session", &id), self.0.idle).await.map_err(failed)?;
        // One of another version of the application is as good as none.
        let user: Option<AuthUser> = text.and_then(|it| serde_json::from_str(&it).ok());
        if user.is_some() {
            self.check_origin(method, headers)?;
        }
        Ok(user)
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
            Sessions::new(MemoryStore::default(), &[SessionKey::random()], b"login".to_vec(), hour, None, &url).unwrap();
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
            assert_eq!(sessions.login(&headers(&sealed)).is_some(), is_good, "{expires}");
        }
        let cookie = sessions.start_login(&login()).unwrap();
        let cookie = Cookie::parse(cookie.to_str().unwrap().to_string()).unwrap();
        let expires = seconds(sessions.login(&headers(cookie.value())).unwrap().1);
        assert!((now + 600..now + 610).contains(&expires), "{expires}");
    }
}
