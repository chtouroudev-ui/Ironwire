//! Sessions of signed-in users. The browser only has a random ID, in a cookie;
//! the rest stays here, so a sign-out really ends it.

use crate::user::AuthUser;
use cookie::{Cookie, SameSite};
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use ironwire_web::settings::invalid;
use ironwire_web::{AppError, BoxError};
use openidconnect::CsrfToken;
use reqwest::Url;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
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

/// Where sessions, and sign-ins that are not finished, are kept.
///
/// A key is a hash of what is in the cookie, so what a store holds lets nobody
/// in. Several instances of an application need a store that they share, such
/// as a table of their database.
pub trait SessionStore: Send + Sync + 'static {
    fn save(&self, key: String, value: String, expires: SystemTime) -> Stored<'_, ()>;

    /// The value, unless it has expired.
    fn load<'a>(&'a self, key: &'a str) -> Stored<'a, Option<String>>;

    /// The value, unless it has expired, and deletes it. Of several calls at
    /// once, only one may get it: in SQL, `DELETE ... RETURNING`.
    fn take<'a>(&'a self, key: &'a str) -> Stored<'a, Option<String>>;
}

/// Keeps sessions in memory: for one instance, until it stops.
pub struct MemoryStore {
    capacity: usize,
    /// Sign-ins that are not finished, and the rest. Anyone can start many
    /// sign-ins, and these must not take the place of sessions.
    maps: [Mutex<Entries>; 2],
}

#[derive(Default)]
struct Entries {
    values: HashMap<String, (String, SystemTime)>,
    /// When the expired ones were last thrown out.
    cleaned_at: Option<Instant>,
}

impl MemoryStore {
    /// Room for this many sessions, and as many unfinished sign-ins. Once it is
    /// full, new ones are refused.
    pub fn new(capacity: usize) -> MemoryStore {
        MemoryStore { capacity, maps: Default::default() }
    }

    fn entries(&self, key: &str) -> MutexGuard<'_, Entries> {
        let map = &self.maps[usize::from(!key.starts_with("login:"))];
        map.lock().unwrap_or_else(|it| it.into_inner())
    }
}

/// 100,000 sessions.
impl Default for MemoryStore {
    fn default() -> MemoryStore {
        MemoryStore::new(100_000)
    }
}

impl SessionStore for MemoryStore {
    fn save(&self, key: String, value: String, expires: SystemTime) -> Stored<'_, ()> {
        Box::pin(async move {
            let mut entries = self.entries(&key);
            // At most once a second, since it looks at all of them.
            let is_full = entries.values.len() >= self.capacity;
            if is_full && entries.cleaned_at.is_none_or(|it| it.elapsed() > Duration::from_secs(1)) {
                let now = SystemTime::now();
                entries.values.retain(|_, it| it.1 > now);
                entries.cleaned_at = Some(Instant::now());
            }
            if entries.values.len() >= self.capacity {
                return Err("the store of sessions is full".into());
            }
            entries.values.insert(key, (value, expires));
            Ok(())
        })
    }

    fn load<'a>(&'a self, key: &'a str) -> Stored<'a, Option<String>> {
        Box::pin(async move {
            let entries = self.entries(key);
            Ok(entries.values.get(key).filter(|it| it.1 > SystemTime::now()).map(|it| it.0.clone()))
        })
    }

    fn take<'a>(&'a self, key: &'a str) -> Stored<'a, Option<String>> {
        Box::pin(async move {
            let entry = self.entries(key).values.remove(key);
            Ok(entry.filter(|it| it.1 > SystemTime::now()).map(|it| it.0))
        })
    }
}

/// A value with its end, which is checked here too, whatever the store does.
#[derive(Serialize, Deserialize)]
struct Dated<T> {
    expires: u64,
    value: T,
}

/// What has to be remembered between the start of a sign-in and its end.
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
    /// How long a session lasts, used or not.
    lifetime: Duration,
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
    pub(crate) fn new(store: impl SessionStore, lifetime: Duration, url: &Url) -> io::Result<Sessions> {
        if lifetime.is_zero() {
            return Err(invalid("a session cannot last 0 seconds"));
        }
        let origin = url.origin().ascii_serialization();
        Ok(Sessions(Arc::new(Inner { store: Box::new(store), lifetime, origin })))
    }

    /// Keeps a value under a new ID, and returns the cookie with that ID. 256
    /// bits of it are random.
    async fn put<T: Serialize>(
        &self,
        name: &'static str,
        kind: &str,
        value: T,
        lifetime: Duration,
    ) -> Result<HeaderValue, AppError> {
        let id = CsrfToken::new_random_len(32).into_secret();
        let expires = SystemTime::now() + lifetime;
        let text = serde_json::to_string(&Dated { expires: seconds(expires), value })?;
        self.0.store.save(key(kind, &id), text, expires).await.map_err(failed)?;
        Ok(cookie(name, &id, lifetime))
    }

    fn read<T: DeserializeOwned>(text: Option<String>) -> Option<T> {
        // One of another version of the application is as good as none.
        let dated: Dated<T> = serde_json::from_str(&text?).ok()?;
        (dated.expires > seconds(SystemTime::now())).then_some(dated.value)
    }

    pub(crate) async fn start_login(&self, login: Login) -> Result<HeaderValue, AppError> {
        self.put(LOGIN, "login", login, LOGIN_TIME).await
    }

    /// The sign-in that this browser has started. It can be had once.
    pub(crate) async fn take_login(&self, headers: &HeaderMap) -> Result<Option<Login>, AppError> {
        let Some(id) = cookie_of(headers, LOGIN) else { return Ok(None) };
        self.0.store.take(&key("login", &id)).await.map(Self::read).map_err(failed)
    }

    pub(crate) fn forget_login() -> HeaderValue {
        cookie(LOGIN, "", Duration::ZERO)
    }

    /// Starts a session, always with a new ID, so that nobody can choose it
    /// before, and ends the one that the browser had.
    pub(crate) async fn start(&self, user: &AuthUser, headers: &HeaderMap) -> Result<HeaderValue, AppError> {
        let cookie = self.put(SESSION, "session", user, self.0.lifetime).await?;
        self.remove(headers).await?;
        Ok(cookie)
    }

    async fn remove(&self, headers: &HeaderMap) -> Result<(), AppError> {
        if let Some(id) = cookie_of(headers, SESSION) {
            self.0.store.take(&key("session", &id)).await.map_err(failed)?;
        }
        Ok(())
    }

    /// Ends the session, and returns the cookie that makes the browser forget.
    pub(crate) async fn end(&self, method: &Method, headers: &HeaderMap) -> Result<HeaderValue, AppError> {
        self.check_origin(method, headers)?;
        self.remove(headers).await?;
        Ok(cookie(SESSION, "", Duration::ZERO))
    }

    pub(crate) async fn user(&self, method: &Method, headers: &HeaderMap) -> Result<Option<AuthUser>, AppError> {
        let Some(id) = cookie_of(headers, SESSION) else { return Ok(None) };
        let user = self.0.store.load(&key("session", &id)).await.map(Self::read).map_err(failed)?;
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
