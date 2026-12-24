//! The argument of a handler that makes it run once.

use crate::table::{self, Hash};
use http_body_util::{BodyExt, Limited};
use ironwire_data::sea_orm::DatabaseTransaction;
use ironwire_data::{DataError, Database};
#[cfg(feature = "security")]
use ironwire_security::{Auth, AuthUser};
use ironwire_web::{
    AppError, Bytes, FromRef, FromRequest, HeaderMap, HeaderValue, IntoResponse, Request, Response, StatusCode, header,
    measure,
};
use sha2::{Digest, Sha256};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const KEY: &str = "idempotency-key";

/// Is in an answer that was given before.
const REPLAYED: &str = "idempotency-replayed";

/// How often an instance deletes the answers whose time is over.
const CLEANING: Duration = Duration::from_secs(60);

type Name = dyn Fn(&Request) -> Option<String> + Send + Sync;

/// Whose key it is.
#[derive(Clone)]
enum Owner {
    #[cfg(feature = "security")]
    User(Auth),
    Name(Arc<Name>),
}

/// How an application keeps the answers to requests that count once: for a day, and of 64 KiB
/// at most, unless it is told otherwise. It has to be the state, or `FromRef` it.
///
/// It needs the migration `IdempotencyTable`.
#[derive(Clone)]
pub struct Idempotency {
    db: Database,
    owner: Owner,
    time: Duration,
    longest: usize,
    cleaned: Arc<Mutex<Option<Instant>>>,
}

impl fmt::Debug for Idempotency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Idempotency").field("time", &self.time).field("longest", &self.longest).finish_non_exhaustive()
    }
}

impl Idempotency {
    /// Each user has keys of their own. Who is not signed in gets the 401 of `auth`.
    #[cfg(feature = "security")]
    pub fn for_users(db: &Database, auth: &Auth) -> Idempotency {
        Idempotency::with(db, Owner::User(auth.clone()))
    }

    /// Each client has keys of its own, by the name that `owner` gives it, such as that of the
    /// owner of an API key. Without a name, the answer is 401.
    ///
    /// **Who has the same name and the same key gets the answer of the first**, so the name has
    /// to come from what was checked. If all have one name, a key has to be a secret.
    pub fn new(db: &Database, owner: impl Fn(&Request) -> Option<String> + Send + Sync + 'static) -> Idempotency {
        Idempotency::with(db, Owner::Name(Arc::new(owner)))
    }

    fn with(db: &Database, owner: Owner) -> Idempotency {
        let time = Duration::from_secs(86_400);
        Idempotency { db: db.clone(), owner, time, longest: 64 << 10, cleaned: Arc::default() }
    }

    /// Keeps answers for this time. **After it, the same request counts again.**
    ///
    /// # Panics
    ///
    /// If it is 0 or more than a year.
    pub fn keep_for(mut self, time: Duration) -> Idempotency {
        assert!(!time.is_zero() && time <= Duration::from_secs(366 * 86_400), "answers cannot be kept for {time:?}");
        self.time = time;
        self
    }

    /// The longest body of an answer. A longer one is a 500, and undoes the work.
    pub fn with_longest_answer(mut self, bytes: usize) -> Idempotency {
        self.longest = bytes;
        self
    }

    /// Whose request it is.
    async fn owner(&self, request: &mut Request) -> Result<[String; 2], AppError> {
        match &self.owner {
            #[cfg(feature = "security")]
            Owner::User(auth) => {
                let user = AuthUser::from_request(request, auth).await?;
                Ok([user.issuer().to_string(), user.subject().to_string()])
            }
            Owner::Name(name) => match name(request) {
                Some(name) => Ok([String::new(), name]),
                None => Err(AppError::new(StatusCode::UNAUTHORIZED)),
            },
        }
    }

    /// Deletes old answers, if it is time for that, beside the request.
    fn clean(&self) {
        let mut cleaned = self.cleaned.lock().unwrap_or_else(|it| it.into_inner());
        if cleaned.is_some_and(|it| it.elapsed() < CLEANING) {
            return;
        }
        *cleaned = Some(Instant::now());
        let db = self.db.clone();
        tokio::spawn(async move {
            if let Err(error) = table::clean(&db).await {
                tracing::warn!(%error, "cannot delete old answers");
            }
        });
    }
}

/// A request that counts once, by its `Idempotency-Key`: 1 to 255 visible characters, such as a
/// UUID, that the client makes for each thing that it wants done, and sends again with each try.
/// Without one, the answer is 400.
///
/// The key belongs to one user, one method and one path. **`Once` has to come before the argument
/// that takes the body**, since a repeat must have the same body. After it, the answer is 500.
///
/// What a repeat gets is the answer of the first time, and nothing after `begin` is done again. A check
/// that has to hold each time, such as for a role, belongs before `begin` or in an argument.
#[must_use = "`begin` says whether to do the work"]
pub struct Once {
    settings: Idempotency,
    id: Hash,
    /// Of what must be the same each time.
    request: Hash,
}

impl fmt::Debug for Once {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Once").finish_non_exhaustive()
    }
}

/// A hash of the parts, each with its length, so that no others look the same.
fn hash(parts: &[&[u8]]) -> Hash {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    hash.finalize().into()
}

fn count(result: &'static str) {
    measure::count(&measure::ONCE, &[("result", result.into())]);
}

/// The key, with or without the quotes that the draft of the IETF asks for and few send.
fn key(headers: &HeaderMap) -> Result<&[u8], AppError> {
    let mut all = headers.get_all(KEY).iter();
    let (Some(value), None) = (all.next(), all.next()) else {
        return Err(AppError::bad_request("This needs one Idempotency-Key, which is the same if you send it again."));
    };
    let value = value.as_bytes();
    let key = value.strip_prefix(b"\"").and_then(|it| it.strip_suffix(b"\"")).unwrap_or(value);
    if key.is_empty() || key.len() > 255 || !key.iter().all(|it| it.is_ascii_graphic() && *it != b'"') {
        return Err(AppError::bad_request("The Idempotency-Key has to have 1 to 255 visible characters."));
    }
    Ok(key)
}

impl<S: Sync> FromRequest<S> for Once
where
    Idempotency: FromRef<S>,
{
    type Rejection = AppError;

    async fn from_request(request: &mut Request, state: &S) -> Result<Once, AppError> {
        // The body is what a repeat is compared by.
        if request.body().is_taken() {
            return Err(AppError::internal("`Once` comes after an argument that has taken the body"));
        }
        let settings = Idempotency::from_ref(state);
        let [issuer, owner] = settings.owner(request).await?;
        let body = Bytes::from_request(request, state).await?;
        let length = request.headers().get(header::CONTENT_LENGTH);
        if body.is_empty() && length.is_some_and(|it| it != "0") {
            return Err(AppError::internal("the body of a request with a length is empty: something has read it before `Once`"));
        }
        let method = request.method().as_str().as_bytes();
        let path = request.uri().path().as_bytes();
        let id = hash(&[issuer.as_bytes(), owner.as_bytes(), method, path, key(request.headers())?]);
        let query = request.uri().query().unwrap_or("").as_bytes();
        let kind = request.headers().get(header::CONTENT_TYPE).map_or(&b""[..], |it| it.as_bytes());
        let hashed = hash(&[query, kind, &body]);
        *request.body_mut() = body.into();
        Ok(Once { settings, id, request: hashed })
    }
}

/// Whether there is something to do.
#[derive(Debug)]
pub enum Turn {
    /// This is the first time, or nothing came of the others.
    First(Work),
    /// It was done. This is the answer that the first one got.
    Again(Response),
}

impl Once {
    /// Begins a transaction, unless the work was done before.
    ///
    /// 409 with `Retry-After` while another request with the same key is at it, and 422 if that
    /// key was for a request with another body or query.
    pub async fn begin(self) -> Result<Turn, AppError> {
        let transaction = self.settings.db.begin().await?;
        if !table::lock(&transaction, &self.id).await.map_err(DataError::from)? {
            let _ = transaction.rollback().await;
            count("too_soon");
            let error = AppError::conflict("The first request with this Idempotency-Key is not finished yet.");
            return Err(error.with_header(header::RETRY_AFTER, HeaderValue::from_static("1")));
        }
        let Some(kept) = table::find(&transaction, &self.id).await? else {
            count("first");
            return Ok(Turn::First(Work { once: self, transaction }));
        };
        let _ = transaction.rollback().await;
        if kept.request != self.request {
            count("not_the_same");
            let error = AppError::new(StatusCode::UNPROCESSABLE_ENTITY);
            return Err(error.with_detail("This Idempotency-Key was used for another request."));
        }
        count("again");
        let mut answer = kept.answer;
        answer.headers_mut().insert(REPLAYED, HeaderValue::from_static("true"));
        Ok(Turn::Again(answer))
    }
}

/// The work of a request, in a transaction. If it is dropped, by `?` or a time limit, all is
/// undone, and the next try begins anew.
#[must_use = "without `commit`, all is undone"]
pub struct Work {
    once: Once,
    transaction: DatabaseTransaction,
}

impl fmt::Debug for Work {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Work").finish_non_exhaustive()
    }
}

impl Work {
    /// Where all the work belongs. **What goes to another connection, or to another service, is
    /// not undone and not done once.** For that, there are `publish` of `ironwire-messaging`,
    /// which sends an event when this is committed, and `key`.
    pub fn db(&self) -> &DatabaseTransaction {
        &self.transaction
    }

    /// The same for each try of this request, and for no other: 64 letters and digits. It is a
    /// key for another service that does what it gets once, such as one for payments.
    pub fn key(&self) -> String {
        self.once.id.iter().map(|it| format!("{it:02x}")).collect()
    }

    /// Commits the work together with its answer, which everybody gets who sends the same again.
    ///
    /// An answer of 400 or more is given, but not kept, and the work is undone. The answer is in
    /// the database in plain text, with its headers. If this is an error, the work can be done or
    /// not, and the client finds out when it asks again.
    pub async fn commit(self, answer: impl IntoResponse) -> Result<Response, AppError> {
        let answer = answer.into_response();
        if answer.status().as_u16() >= 400 {
            let _ = self.transaction.rollback().await;
            return Ok(answer);
        }
        let settings = &self.once.settings;
        let (mut parts, body) = answer.into_parts();
        let body = Limited::new(body, settings.longest).collect().await;
        let body = body.map_err(|it| AppError::internal(format!("an answer cannot be kept: {it}")))?.to_bytes();
        parts.headers.remove(REPLAYED);
        let kept = (parts.status, &parts.headers, &body);
        let keep = table::keep(&self.transaction, &self.once.id, &self.once.request, kept, settings.time);
        keep.await.map_err(DataError::from)?;
        self.transaction.commit().await.map_err(DataError::from)?;
        settings.clean();
        Ok(Response::from_parts(parts, body.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(values: &[&'static str]) -> Option<String> {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(KEY, HeaderValue::from_static(value));
        }
        key(&headers).ok().map(|it| String::from_utf8(it.to_vec()).unwrap())
    }

    #[test]
    fn keys() {
        assert_eq!(read(&["8e03978e-40d5"]).as_deref(), Some("8e03978e-40d5"));
        assert_eq!(read(&["\"8e03978e-40d5\""]).as_deref(), Some("8e03978e-40d5"));
        for bad in [&[][..], &["a", "a"], &[""], &["\"\""], &["a b"], &["\"a"], &["a\""], &["a\"b"], &["a, b"]] {
            assert_eq!(read(bad), None, "{bad:?}");
        }
        assert!(read(&[Box::leak("a".repeat(255).into_boxed_str())]).is_some());
        assert!(read(&[Box::leak("a".repeat(256).into_boxed_str())]).is_none());
    }

    #[test]
    fn no_two_look_the_same() {
        assert_ne!(hash(&[b"ab", b"c"]), hash(&[b"a", b"bc"]));
        assert_ne!(hash(&[b"ab"]), hash(&[b"ab", b""]));
    }
}
