//! Services, as routes of a `Router`.

use crate::deadline::{self, Deadline};
use crate::ending::{Ending, Held, Known, Methods, follow, late};
use crate::health::{Check, Watched};
use crate::messages::Messages;
use http::{StatusCode, Version};
use ironwire_web::measure::GRPC_SERVED;
use ironwire_web::{AppError, Body, BoxError, Request, Response, Room, Router, is_grpc, post};
use std::convert::Infallible;
use std::error::Error;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tokio::time::timeout_at;
use tonic::server::NamedService;
use tonic::{Code, Status};
use tonic_health::pb::health_server::HealthServer;
use tower_service::Service;
use tracing::Instrument;
use tracing::field::Empty;

type Answer = http::Response<tonic::body::Body>;
type Run = Arc<dyn Fn(http::Request<tonic::body::Body>) -> Pin<Box<dyn Future<Output = Answer> + Send>> + Send + Sync>;

/// One service.
#[derive(Clone)]
struct Call {
    run: Run,
    methods: Methods,
}

/// gRPC services, and the limits that hold for each of their calls.
///
/// What it does not have, the server has: `Config` limits the connections, the calls of one connection
/// (`max_streams`), and the memory for messages (`max_bodies`): each call counts its longest message until it is over. Middleware is that of a `Router`:
/// `into_router().route_layer(...)`. An answer of a middleware, such as a 401, has no gRPC status. gRPC says what a
/// client makes of it: `UNAUTHENTICATED` of 401, `PERMISSION_DENIED` of 403, `UNAVAILABLE` of 429 and 503.
pub struct Grpc {
    services: Vec<(&'static str, Call)>,
    max_message: usize,
    message_timeout: Duration,
    longest_call: Duration,
    #[cfg(feature = "security")]
    auth: Option<ironwire_security::Auth>,
    health: Option<Check>,
}

impl Default for Grpc {
    fn default() -> Grpc {
        Grpc::new()
    }
}

impl Grpc {
    pub fn new() -> Grpc {
        Grpc {
            services: Vec::new(),
            max_message: 256 << 10,
            message_timeout: Duration::from_secs(10),
            longest_call: Duration::from_secs(30),
            #[cfg(feature = "security")]
            auth: None,
            health: None,
        }
    }

    /// The longest message that a client can send, 256 KiB unless this says so. A longer one is
    /// `RESOURCE_EXHAUSTED`, before there is memory for it.
    ///
    /// It is the length on the wire. A service that accepts compressed messages needs its own
    /// `max_decoding_message_size` too: 4 MiB otherwise.
    pub fn max_message(mut self, bytes: usize) -> Grpc {
        self.max_message = bytes;
        self
    }

    /// How long one message may take to arrive once it has begun: 10 seconds unless this says so. Between two
    /// messages, a client can take as long as the call has.
    pub fn message_timeout(mut self, longest: Duration) -> Grpc {
        self.message_timeout = longest;
        self
    }

    /// How long a call may take, with all its messages: 30 seconds unless this says so. A client that waits
    /// less long says so in `grpc-timeout`. Then the call ends with `DEADLINE_EXCEEDED`, and its handler is
    /// dropped where it waits.
    ///
    /// Streams that stay open need more. They are cut when the server stops, after `Config::grace`.
    pub fn longest_call(mut self, longest: Duration) -> Grpc {
        self.longest_call = longest;
        self
    }

    /// Only answers those who are signed in, by a token in `authorization` or a session. The others get
    /// `UNAUTHENTICATED`. The `AuthUser` is in the extensions of the `tonic::Request`. The service of `health`
    /// answers everybody.
    ///
    /// A stream ends with `UNAUTHENTICATED` when `AuthUser::expires` is over, in either direction. So it does behind
    /// the middleware of `Auth`. A single answer that the handler was still at work on is sent.
    #[cfg(feature = "security")]
    pub fn signed_in(mut self, auth: &ironwire_security::Auth) -> Grpc {
        self.auth = Some(auth.clone());
        self
    }

    /// Adds a service: what `tonic-prost-build` calls `...Server::new(handlers)`.
    ///
    /// # Panics
    ///
    /// If there is one with this name.
    pub fn service<T>(mut self, service: T) -> Grpc
    where
        T: Service<http::Request<tonic::body::Body>, Response = Answer, Error = Infallible>,
        T: NamedService + Clone + Send + Sync + 'static,
        T::Future: Send + 'static,
    {
        assert!(self.services.iter().all(|it| it.0 != T::NAME), "there are two services {}", T::NAME);
        let call = move |request| -> Pin<Box<dyn Future<Output = Answer> + Send>> {
            // The code that `tonic` makes is always ready.
            let answer = service.clone().call(request);
            Box::pin(async move {
                let Ok(answer) = answer.await;
                answer
            })
        };
        self.services.push((T::NAME, Call { run: Arc::new(call), methods: Methods::default() }));
        self
    }

    /// Adds `grpc.health.v1.Health`, which Kubernetes and load balancers ask. A service that is here is
    /// `SERVING` as long as `check` is `Ok`, which gets 2 seconds, and the server is not stopping. Why it is not, only
    /// the log says. Anybody can ask, so `check` runs once at a time and once a second at most, whoever asks.
    pub fn health<F, E>(mut self, check: impl Fn() -> F + Send + Sync + 'static) -> Grpc
    where
        F: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<BoxError>,
    {
        self.health = Some(Arc::new(move || {
            let result = check();
            Box::pin(async move { result.await.map_err(Into::into) })
        }));
        self
    }

    /// The routes of the services: `POST /package.Service/:method`.
    pub fn into_router<S: Clone + Send + Sync + 'static>(mut self) -> Router<S> {
        let limits = Limits {
            max_message: self.max_message,
            message_timeout: self.message_timeout,
            longest_call: self.longest_call,
        };
        let mut open = None;
        if let Some(check) = self.health.take() {
            let names = self.services.iter().map(|it| it.0).collect();
            let health = std::mem::take(&mut self.services);
            self = self.service(HealthServer::new(Watched::new(names, check)));
            open = self.services.pop();
            self.services = health;
        }
        let guard = Guard {
            #[cfg(feature = "security")]
            auth: self.auth,
        };
        let all = self.services.into_iter().map(|it| (it, guard.clone()));
        let all = all.chain(open.map(|it| (it, Guard::default())));
        all.fold(Router::new(), |router, ((name, call), guard)| {
            let handler = move |request: Request| {
                let (call, guard) = (call.clone(), guard.clone());
                async move { answer(name, &call, &guard, limits, request).await }
            };
            // The server gives a little more, since the end by our own clock is a better answer.
            let methods = post(handler).streamed(limits.longest_call + Duration::from_secs(1));
            router.route(&format!("/{name}/:method"), methods)
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub max_message: usize,
    pub message_timeout: Duration,
    pub longest_call: Duration,
}

/// Who may call.
#[derive(Clone, Default)]
struct Guard {
    #[cfg(feature = "security")]
    auth: Option<ironwire_security::Auth>,
}

impl Guard {
    #[cfg_attr(not(feature = "security"), expect(clippy::unused_async, reason = "with the feature, it waits"))]
    async fn check(&self, _request: &mut Request) -> Result<Option<SystemTime>, Status> {
        #[cfg(feature = "security")]
        if let Some(auth) = &self.auth {
            let (method, headers) = (_request.method(), _request.headers());
            let user = auth.authenticate(method, headers, _request.extensions()).await.map_err(to_status)?;
            let expires = user.expires();
            _request.extensions_mut().insert(user);
            return Ok(expires);
        }
        #[cfg(feature = "security")]
        return Ok(ironwire_security::AuthUser::of(_request.extensions()).and_then(|it| it.expires()));
        #[cfg(not(feature = "security"))]
        Ok(None)
    }
}

/// The status for an error of the other crates of Ironwire, for a handler that ends with it. What a client may not
/// see, the cause of an error of the server, is in the log only.
#[expect(clippy::needless_pass_by_value, reason = "for `map_err`")]
pub fn to_status(error: AppError) -> Status {
    let code = match error.status().as_u16() {
        400 | 413 | 415 | 422 => Code::InvalidArgument,
        401 => Code::Unauthenticated,
        403 => Code::PermissionDenied,
        404 | 410 => Code::NotFound,
        409 => Code::Aborted,
        412 | 428 => Code::FailedPrecondition,
        429 => Code::ResourceExhausted,
        501 => Code::Unimplemented,
        502 | 503 => Code::Unavailable,
        504 => Code::DeadlineExceeded,
        _ => Code::Internal,
    };
    if error.status().is_server_error() {
        let cause = error.cause().map(|it| {
            let it: &(dyn Error + 'static) = &**it;
            tracing::field::display(it)
        });
        tracing::error!(status = error.status().as_u16(), cause, "a call has failed");
    }
    let detail = error.detail().or(error.status().canonical_reason()).unwrap_or_default();
    Status::new(code, detail)
}

/// The status for a handler that has asked another service in vain. Without this, `?` sends the client the
/// message and the metadata of that service, which can say more of the inside than it may see. This keeps no more
/// than that it was not there (`UNAVAILABLE`) or too slow (`DEADLINE_EXCEEDED`); all else is `INTERNAL`. The log has the
/// code and the message.
///
/// What the client may know, such as `NOT_FOUND`, the handler has to say itself, before.
#[expect(clippy::needless_pass_by_value, reason = "for `map_err`")]
pub fn opaque(status: Status) -> Status {
    tracing::error!(code = ?status.code(), message = status.message(), "a call to another service has failed");
    match status.code() {
        Code::Unavailable => Status::unavailable("Service Unavailable"),
        Code::DeadlineExceeded => Status::deadline_exceeded("Gateway Timeout"),
        _ => Status::internal("Internal Server Error"),
    }
}

/// Answers one call.
async fn answer(name: &str, call: &Call, guard: &Guard, limits: Limits, mut request: Request) -> Result<Response, AppError> {
    // Its end is in the trailers, which our HTTP/1.1 does not send.
    if request.version() < Version::HTTP_2 {
        return Err(AppError::new(StatusCode::HTTP_VERSION_NOT_SUPPORTED).with_detail("gRPC needs HTTP/2."));
    }
    if !is_grpc(request.headers()) {
        return Err(AppError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE).with_detail("This is a gRPC service."));
    }
    let method = request.uri().path().trim_start_matches('/').to_string();
    let begin = Instant::now();
    let span = tracing::info_span!(
        "rpc",
        otel.name = method,
        otel.status_code = Empty,
        rpc.system.name = "grpc",
        rpc.method = method,
        rpc.response.status_code = Empty,
    );
    let known = Known::new(&call.methods);
    let begun = known.asked.clone();
    let ending =
        Ending { metric: &GRPC_SERVED, span: span.clone(), method, known: Some(known), address: None, begin, code: None };
    let asked = deadline::read(request.headers());
    let time = asked.unwrap_or_default().unwrap_or(limits.longest_call).min(limits.longest_call);
    let deadline = Deadline(begin + time);
    let room = request.extensions_mut().remove::<Room>();
    let mut held = Held::new(None, room.clone());
    let work = async {
        if asked.is_err() {
            return Status::invalid_argument("grpc-timeout is not a time").into_http();
        }
        let ends = match guard.check(&mut request).await {
            Ok(expires) => expires.map(|it| it.duration_since(SystemTime::now()).unwrap_or_default()),
            Err(status) => return status.into_http(),
        };
        // It only counts if it is before the end of the call.
        let ends = ends.filter(|it| *it < deadline.left()).map(|it| tokio::time::Instant::now() + it);
        held = Held::new(ends, room.clone());
        request.extensions_mut().insert(deadline);
        let request = request.map(|body| tonic::body::Body::new(Messages::new(body, limits, room, ends, begun)));
        (call.run)(request).await
    };
    let answer = timeout_at(deadline.0.into(), deadline.scope(work)).instrument(span).await;
    let answer = answer.unwrap_or_else(|_| late().into_http());
    tracing::trace!(service = name, "answered");
    Ok(follow(answer, deadline, held, ending).map(Body::new))
}
