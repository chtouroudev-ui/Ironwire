//! The middleware.

use crate::memory::{Id, Memory};
use crate::rate::Rate;
#[cfg(feature = "redis")]
use crate::shared::{Shared, WhenAway};
#[cfg(feature = "redis")]
use ironwire_redis::Redis;
#[cfg(feature = "security")]
use ironwire_security::{Auth, AuthUser};
#[cfg(feature = "security")]
use ironwire_web::FromRequest;
use ironwire_web::{AppError, HeaderValue, IntoResponse, PeerAddr, Request, Response, StatusCode, header, measure};
use sha2::{Digest, Sha256};
use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tower_layer::Layer;
use tower_service::Service;

/// How many clients an instance counts at most, unless it is told otherwise.
const ROOM: usize = 100_000;

type Name = dyn Fn(&Request) -> Option<String> + Send + Sync;

/// Whom a request is from.
#[derive(Clone)]
enum By {
    Address,
    #[cfg(feature = "security")]
    User(Auth),
    Name(Arc<Name>),
}

/// Lets each client send so many requests, and answers 429 with `Retry-After` to the others.
/// A clone counts together with the first one.
///
/// It is a middleware for `Router::route_layer`, so that `/health` and `/ready`, which a load
/// balancer asks all the time, are not counted. `Router::layer` counts all, 404s too. To count
/// by something in the request itself, such as an e-mail address, a handler calls `check`.
///
/// **A client is an address** unless you say otherwise: an IPv4 address, or a /64 network of
/// IPv6. That is the address of the connection: **behind a proxy all clients are one**, since
/// this reads no `X-Forwarded-For`, which anybody can send. There, count by user or with `by`,
/// or let the proxy do it. People behind one router share an address too.
///
/// The body of a request has arrived before it is counted. What it costs to read it is
/// limited by the settings of the server.
#[derive(Clone)]
pub struct RateLimit {
    name: Arc<str>,
    rate: Rate,
    by: By,
    here: Arc<Memory>,
    #[cfg(feature = "redis")]
    shared: Option<Shared>,
}

impl fmt::Debug for RateLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RateLimit").field("name", &self.name).field("rate", &self.rate).finish_non_exhaustive()
    }
}

impl RateLimit {
    /// A limit for each address, which this instance counts in its memory. The name is for the
    /// log and for Redis, and each limit of an application needs its own.
    pub fn new(name: &str, rate: Rate) -> RateLimit {
        RateLimit {
            name: name.into(),
            rate,
            by: By::Address,
            here: Arc::new(Memory::new(ROOM)),
            #[cfg(feature = "redis")]
            shared: None,
        }
    }

    /// A limit for each user. Requests of nobody count for their address, also those with
    /// a token that is not valid: whether they may go on is for the route to say.
    ///
    /// To know the user can cost a question to another server or to a database. A limit for
    /// addresses around this one keeps those few.
    #[cfg(feature = "security")]
    pub fn by_user(mut self, auth: &Auth) -> RateLimit {
        self.by = By::User(auth.clone());
        self
    }

    /// A limit for each client by the name that `name` gives it, such as that of the owner of an
    /// API key. A request without a name counts for its address.
    ///
    /// **Give a name only to what you have checked.** By the text of a header that anybody can
    /// send, a client is a new one each time that it changes it, and has no limit.
    ///
    /// ```
    /// use ironwire_limits::{Rate, RateLimit};
    /// use std::collections::HashMap;
    ///
    /// let keys = HashMap::from([("k-81f2".to_string(), "Ada's shop".to_string())]);
    /// let limit = RateLimit::new("partners", Rate::per_minute(600)).by(move |request| {
    ///     keys.get(request.headers().get("x-api-key")?.to_str().ok()?).cloned()
    /// });
    /// # let _ = limit;
    /// ```
    pub fn by(mut self, name: impl Fn(&Request) -> Option<String> + Send + Sync + 'static) -> RateLimit {
        self.by = By::Name(Arc::new(name));
        self
    }

    /// Counts in Redis, together with all instances that share it. Each request asks Redis
    /// once, in one step, and `when_away` says what to do if that does not work.
    ///
    /// Redis has a hash of who the client is. That hides no address: there are few enough to
    /// try them all. If Redis loses its data, all begin anew.
    #[cfg(feature = "redis")]
    pub fn in_redis(mut self, redis: &Redis, when_away: WhenAway) -> RateLimit {
        self.shared = Some(Shared::new(redis, when_away));
        self
    }

    /// How many clients this instance counts at most, 100,000 unless this says otherwise. Each
    /// takes some 50 bytes. If there are more, it forgets those who have sent the least.
    ///
    /// # Panics
    ///
    /// If it is less than 1,024.
    pub fn with_room_for(mut self, clients: usize) -> RateLimit {
        self.here = Arc::new(Memory::new(clients));
        self
    }

    /// Counts one for `client`, whatever that is, for a limit that a handler asks about. 429 if
    /// it is too much. It has nothing to do with the addresses and users of the middleware.
    pub async fn check(&self, client: &str) -> Result<(), AppError> {
        self.take(id(&["check", client])).await
    }

    async fn take(&self, id: Id) -> Result<(), AppError> {
        #[cfg(feature = "redis")]
        if let Some(shared) = &self.shared {
            match shared.take(&self.name, id, self.rate).await {
                Some(result) => return result.map_err(|it| self.refused(it)),
                None if shared.when_away == WhenAway::Refuse => {
                    self.count("redis_away");
                    let error = AppError::new(StatusCode::SERVICE_UNAVAILABLE);
                    return Err(error.with_header(header::RETRY_AFTER, HeaderValue::from_static("1")));
                }
                None => {}
            }
        }
        self.here.take(id, self.rate).map_err(|it| self.refused(it))
    }

    fn count(&self, reason: &'static str) {
        measure::count(&measure::LIMITED, &[("limit", self.name.to_string().into()), ("reason", reason.into())]);
    }

    fn refused(&self, wait: u64) -> AppError {
        self.count("too_many");
        tracing::debug!(limit = %self.name, "a client has sent too many requests");
        let wait = HeaderValue::from(wait.div_ceil(1_000_000));
        let error = AppError::new(StatusCode::TOO_MANY_REQUESTS).with_detail("You have sent too many requests.");
        error.with_header(header::RETRY_AFTER, wait)
    }

    /// Whom a request is from.
    async fn client(&self, request: &mut Request) -> Id {
        match &self.by {
            By::Address => {}
            #[cfg(feature = "security")]
            By::User(auth) => {
                if let Ok(user) = AuthUser::from_request(request, auth).await {
                    return id(&["user", user.issuer(), user.subject()]);
                }
            }
            By::Name(name) => {
                if let Some(name) = name(request) {
                    return id(&["name", &name]);
                }
            }
        }
        let address = PeerAddr::of(request.extensions()).map(|it| it.network().to_string());
        id(&["address", address.as_deref().unwrap_or("none")])
    }
}

/// A hash of the parts, each with its length, so that no others look the same.
fn id(parts: &[&str]) -> Id {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    hash.finalize()[..16].try_into().expect("it has 32 bytes")
}

impl<S> Layer<S> for RateLimit {
    type Service = Limited<S>;

    fn layer(&self, inner: S) -> Limited<S> {
        Limited { limit: self.clone(), inner }
    }
}

/// What `RateLimit` makes of a service.
#[derive(Clone)]
pub struct Limited<S> {
    limit: RateLimit,
    inner: S,
}

impl<S> Service<Request> for Limited<S>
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
        let limit = self.limit.clone();
        Box::pin(async move {
            let client = limit.client(&mut request).await;
            match limit.take(client).await {
                Ok(()) => inner.call(request).await,
                Err(error) => Ok(error.into_response()),
            }
        })
    }
}
