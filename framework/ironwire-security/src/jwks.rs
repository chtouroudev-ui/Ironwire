//! The public keys of an issuer: read from its JWKS URL, kept, and read again
//! when they are old or when a token names a key that is not among them.

use crate::Algorithm;
use crate::fetch::{FetchError, Http};
use jsonwebtoken::DecodingKey;
use jsonwebtoken::jwk::{AlgorithmParameters, EllipticCurve, Jwk, KeyAlgorithm, KeyOperations, PublicKeyUse};
use reqwest::Url;
use serde::Deserialize;
use std::fmt;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// How long keys are kept, and how often they may be asked for.
#[derive(Clone, Copy, Debug)]
pub struct KeyCache {
    /// After this, the keys are read again. 10 minutes.
    pub refresh_after: Duration,
    /// If the issuer does not answer, the keys are used up to this age. 1 hour.
    /// A key that the issuer withdraws can be accepted for as long.
    pub keep_for: Duration,
    /// The time between two requests to the issuer, whatever happens, so that
    /// tokens with made-up key IDs cannot flood it. 30 s.
    pub min_interval: Duration,
}

impl Default for KeyCache {
    fn default() -> KeyCache {
        KeyCache {
            refresh_after: Duration::from_secs(600),
            keep_for: Duration::from_secs(3600),
            min_interval: Duration::from_secs(30),
        }
    }
}

/// One key, and the algorithms that a token signed with it can have: those of
/// the allow-list that fit the key.
pub(crate) struct Key {
    pub id: Option<String>,
    pub key: DecodingKey,
    pub algorithms: Vec<jsonwebtoken::Algorithm>,
}

pub(crate) struct KeySet {
    pub keys: Vec<Key>,
    /// The JWKS as it came, for `openidconnect`.
    pub text: Vec<u8>,
    read_at: Instant,
}

impl KeySet {
    fn parse(text: Vec<u8>, allowed: &[Algorithm]) -> Result<KeySet, KeysError> {
        #[derive(Deserialize)]
        struct Set {
            keys: Vec<serde_json::Value>,
        }
        let set: Set = serde_json::from_slice(&text).map_err(|_| KeysError::NotKeys)?;
        // A key that cannot be used, such as one for encryption, does not spoil
        // the others.
        let keys: Vec<Key> = set.keys.into_iter().filter_map(|it| usable(it, allowed)).collect();
        if keys.is_empty() {
            return Err(KeysError::NoKey);
        }
        Ok(KeySet { keys, text, read_at: Instant::now() })
    }

    /// The key that a token names. One without a key ID can only mean the only
    /// key.
    pub fn find(&self, id: Option<&str>) -> Option<&Key> {
        match (id, &self.keys[..]) {
            (Some(id), keys) => keys.iter().find(|it| it.id.as_deref() == Some(id)),
            (None, [only]) => Some(only),
            (None, _) => None,
        }
    }
}

fn usable(value: serde_json::Value, allowed: &[Algorithm]) -> Option<Key> {
    use jsonwebtoken::Algorithm::*;
    let jwk: Jwk = serde_json::from_value(value).ok()?;
    if !matches!(jwk.common.public_key_use, None | Some(PublicKeyUse::Signature)) {
        return None;
    }
    if jwk.common.key_operations.as_ref().is_some_and(|it| !it.contains(&KeyOperations::Verify)) {
        return None;
    }
    // Never a symmetric key: whoever reads it could sign with it.
    let fits: &[jsonwebtoken::Algorithm] = match &jwk.algorithm {
        AlgorithmParameters::RSA(_) => &[RS256, RS384, RS512, PS256, PS384, PS512],
        AlgorithmParameters::EllipticCurve(it) if it.curve == EllipticCurve::P256 => &[ES256],
        AlgorithmParameters::EllipticCurve(it) if it.curve == EllipticCurve::P384 => &[ES384],
        AlgorithmParameters::OctetKeyPair(it) if it.curve == EllipticCurve::Ed25519 => &[EdDSA],
        _ => return None,
    };
    let is_allowed = |it: &jsonwebtoken::Algorithm| {
        allowed.iter().any(|allowed| allowed.for_tokens() == *it)
            && jwk.common.key_algorithm.as_ref().is_none_or(|own| *own == KeyAlgorithm::from(*it))
    };
    let algorithms: Vec<_> = fits.iter().copied().filter(is_allowed).collect();
    if algorithms.is_empty() {
        return None;
    }
    let key = DecodingKey::from_jwk(&jwk).ok()?;
    Some(Key { id: jwk.common.key_id, key, algorithms })
}

/// Why there are no keys to check a token with.
#[derive(Clone, Debug)]
pub(crate) enum KeysError {
    Fetch(Arc<FetchError>),
    NotKeys,
    NoKey,
    /// They were just asked for, in vain.
    Waiting,
}

impl fmt::Display for KeysError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeysError::Fetch(error) => write!(f, "cannot read the keys of the issuer: {error}"),
            KeysError::NotKeys => f.write_str("the JWKS of the issuer is not one"),
            KeysError::NoKey => f.write_str("the JWKS of the issuer has no key for the allowed algorithms"),
            KeysError::Waiting => f.write_str("the keys of the issuer could not be read a moment ago"),
        }
    }
}

impl std::error::Error for KeysError {}

#[derive(Clone)]
pub(crate) struct Keys(Arc<Shared>);

struct Shared {
    http: Http,
    url: Url,
    allowed: Vec<Algorithm>,
    cache: KeyCache,
    set: RwLock<Option<Arc<KeySet>>>,
    /// When the issuer was last asked. Locked while it is.
    asked_at: Mutex<Option<Instant>>,
}

impl Keys {
    pub fn new(http: Http, url: Url, allowed: Vec<Algorithm>, cache: KeyCache) -> Keys {
        Keys(Arc::new(Shared { http, url, allowed, cache, set: RwLock::new(None), asked_at: Mutex::new(None) }))
    }

    fn kept(&self) -> Option<Arc<KeySet>> {
        let set = self.0.set.read().unwrap_or_else(|it| it.into_inner()).clone();
        set.filter(|it| it.read_at.elapsed() < self.0.cache.keep_for)
    }

    /// The keys, read first if there are none or if they are old.
    pub async fn current(&self) -> Result<Arc<KeySet>, KeysError> {
        match self.kept() {
            Some(set) if set.read_at.elapsed() < self.0.cache.refresh_after => Ok(set),
            Some(set) => match self.0.asked_at.try_lock() {
                // One request reads them again, the others go on with these.
                Ok(asked_at) => match self.ask(asked_at).await {
                    Ok(new) => Ok(new),
                    Err(KeysError::Waiting) => Ok(set),
                    Err(error) => {
                        tracing::warn!(error = %error, "the keys of the issuer are old, and still used");
                        Ok(set)
                    }
                },
                Err(_) => Ok(set),
            },
            None => {
                let asked_at = self.0.asked_at.lock().await;
                // Another request may have read them meanwhile.
                match self.kept() {
                    Some(set) => Ok(set),
                    None => self.ask(asked_at).await,
                }
            }
        }
    }

    /// Newer keys than `old`, which lacks one. `None` if there are none, or
    /// none yet: the issuer is not asked more often than `min_interval`.
    pub async fn newer_than(&self, old: &Arc<KeySet>) -> Option<Arc<KeySet>> {
        let asked_at = self.0.asked_at.lock().await;
        if let Some(set) = self.kept().filter(|it| !Arc::ptr_eq(it, old)) {
            return Some(set);
        }
        match self.ask(asked_at).await {
            Ok(set) => Some(set),
            Err(KeysError::Waiting) => None,
            Err(error) => {
                tracing::warn!(error = %error, "a token names an unknown key");
                None
            }
        }
    }

    async fn ask(&self, mut asked_at: tokio::sync::MutexGuard<'_, Option<Instant>>) -> Result<Arc<KeySet>, KeysError> {
        if asked_at.is_some_and(|it| it.elapsed() < self.0.cache.min_interval) {
            return Err(KeysError::Waiting);
        }
        *asked_at = Some(Instant::now());
        // In a task of its own: a client that hangs up must not stop it, or it
        // could keep new keys away from everybody.
        let shared = self.0.clone();
        let reading = tokio::spawn(async move {
            let text = shared.http.get(&shared.url).await.map_err(|it| KeysError::Fetch(Arc::new(it)))?;
            let set = Arc::new(KeySet::parse(text, &shared.allowed)?);
            *shared.set.write().unwrap_or_else(|it| it.into_inner()) = Some(set.clone());
            tracing::debug!(keys = set.keys.len(), "read the keys of the issuer");
            Ok(set)
        });
        reading.await.unwrap_or(Err(KeysError::Waiting))
    }
}
