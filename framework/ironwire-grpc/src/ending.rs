//! What happens to an answer until its last trailer: its deadline, and how the call has ended.

use crate::deadline::Deadline;
use bytes::Bytes;
use http::{HeaderMap, Response};
use http_body::Frame;
use ironwire_web::Room;
use ironwire_web::measure::{self, Metric};
use std::collections::HashSet;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::task::{Context, Poll};
use std::time::Instant;
use tokio::time::{self, Sleep, sleep_until};
use tonic::body::Body;
use tonic::{Code, Status};
use tracing::Span;

/// The name of a code in OpenTelemetry's semantic conventions.
fn name(code: Code) -> &'static str {
    match code {
        Code::Ok => "OK",
        Code::Cancelled => "CANCELLED",
        Code::Unknown => "UNKNOWN",
        Code::InvalidArgument => "INVALID_ARGUMENT",
        Code::DeadlineExceeded => "DEADLINE_EXCEEDED",
        Code::NotFound => "NOT_FOUND",
        Code::AlreadyExists => "ALREADY_EXISTS",
        Code::PermissionDenied => "PERMISSION_DENIED",
        Code::ResourceExhausted => "RESOURCE_EXHAUSTED",
        Code::FailedPrecondition => "FAILED_PRECONDITION",
        Code::Aborted => "ABORTED",
        Code::OutOfRange => "OUT_OF_RANGE",
        Code::Unimplemented => "UNIMPLEMENTED",
        Code::Internal => "INTERNAL",
        Code::Unavailable => "UNAVAILABLE",
        Code::DataLoss => "DATA_LOSS",
        Code::Unauthenticated => "UNAUTHENTICATED",
    }
}

fn code(headers: &HeaderMap) -> Option<Code> {
    headers.get(Status::GRPC_STATUS).map(|it| Code::from_bytes(it.as_bytes()))
}

/// The methods of a service that exist, as calls have shown. `tonic` has no list of them, and a client can ask for any.
#[derive(Clone, Default)]
pub(crate) struct Methods(Arc<RwLock<HashSet<String>>>);

/// Whether the method of a call is one that exists.
#[derive(Default)]
pub(crate) struct Known {
    methods: Methods,
    /// Set by the first that asks for the messages of this call: `tonic` does so for no other method.
    pub asked: Arc<AtomicBool>,
}

impl Known {
    pub fn new(methods: &Methods) -> Known {
        Known { methods: methods.clone(), asked: Arc::default() }
    }

    fn is(&self, method: &str) -> bool {
        let read = self.methods.0.read().unwrap_or_else(PoisonError::into_inner).contains(method);
        if !read && self.asked.load(Ordering::Relaxed) {
            self.methods.0.write().unwrap_or_else(PoisonError::into_inner).insert(method.to_string());
            return true;
        }
        read
    }
}

/// What the metrics call a method. Nobody can fill them with names of some that do not exist. `known` is not there for
/// a client: it asks for those that it has the code for.
fn label<'a>(method: &'a str, code: Code, known: Option<&Known>) -> &'a str {
    if code == Code::Unimplemented || known.is_some_and(|it| !it.is(method)) { "_OTHER" } else { method }
}

/// One call. Ends its span and measures it when it is dropped, however it ended.
pub(crate) struct Ending {
    pub metric: &'static Metric,
    pub span: Span,
    /// The label of its method, if it is known.
    pub method: String,
    pub known: Option<Known>,
    /// The name of the service that is called, for a client.
    pub address: Option<String>,
    pub begin: Instant,
    /// None if whoever asked did not wait for the end.
    pub code: Option<Code>,
}

impl Drop for Ending {
    fn drop(&mut self) {
        let code = self.code.unwrap_or(Code::Cancelled);
        self.span.record("rpc.response.status_code", name(code));
        let is_fault = matches!(
            code,
            Code::Unknown | Code::DeadlineExceeded | Code::Unimplemented | Code::Internal | Code::Unavailable | Code::DataLoss
        );
        // Whoever calls sees any other answer as a failure too.
        if is_fault || (self.address.is_some() && code != Code::Ok) {
            self.span.record("otel.status_code", "ERROR");
        }
        let method = label(&self.method, code, self.known.as_ref());
        let mut labels =
            vec![("rpc.system.name", "grpc"), ("rpc.method", method), ("rpc.response.status_code", name(code))];
        labels.extend(self.address.as_deref().map(|it| ("server.address", it)));
        measure::time(self.metric, &labels, self.begin.elapsed());
    }
}

/// The body of an answer, until its trailers or its deadline.
struct Timed {
    /// None once it has ended. Then nothing of it is left at work.
    body: Option<Body>,
    clock: Pin<Box<Sleep>>,
    deadline: Deadline,
    held: Held,
    /// Whether there was a message. The only one of a call that is no stream may come late: its work is done.
    has_answered: bool,
    ending: Ending,
}

impl Timed {
    /// Ends the answer here, with this status.
    fn end(&mut self, status: &Status) -> Frame<Bytes> {
        self.body = None;
        self.ending.code = Some(status.code());
        let mut trailers = HeaderMap::new();
        let _ = status.add_header(&mut trailers);
        Frame::trailers(trailers)
    }
}

/// What a call of a server has until its end.
#[derive(Default)]
pub(crate) struct Held {
    /// Until when the client is signed in.
    pub ends: Option<Pin<Box<Sleep>>>,
    /// Until this is gone, its messages count.
    _room: Option<Room>,
}

impl Held {
    pub fn new(ends: Option<time::Instant>, room: Option<Room>) -> Held {
        Held { ends: ends.map(|it| Box::pin(sleep_until(it))), _room: room }
    }
}

impl http_body::Body for Timed {
    type Data = Bytes;
    type Error = Status;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Status>>> {
        let this = &mut *self;
        if this.body.is_none() {
            return Poll::Ready(None);
        }
        // The clock first, or a stream that never pauses would not end.
        if this.clock.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Some(Ok(this.end(&late()))));
        }
        let is_signed_out = this.held.ends.as_mut().is_some_and(|it| it.as_mut().poll(cx).is_ready());
        let Some(body) = &mut this.body else { return Poll::Ready(None) };
        let _entered = this.ending.span.enter();
        // What a handler calls while it makes the next message waits no longer than its own client.
        let result = this.deadline.sync_scope(|| Pin::new(body).poll_frame(cx));
        drop(_entered);
        if is_signed_out {
            let may_pass = match &result {
                Poll::Ready(Some(Ok(frame))) => frame.is_trailers() || !this.has_answered,
                Poll::Ready(_) => true,
                Poll::Pending => false,
            };
            if !may_pass {
                return Poll::Ready(Some(Ok(this.end(&signed_out()))));
            }
        }
        match &result {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(trailers) = frame.trailers_ref() {
                    this.ending.code = Some(code(trailers).unwrap_or(Code::Unknown));
                    this.body = None;
                } else {
                    this.has_answered = true;
                }
            }
            Poll::Ready(Some(Err(error))) => {
                this.ending.code = Some(error.code());
                this.body = None;
            }
            Poll::Ready(None) => {
                this.ending.code.get_or_insert(Code::Unknown);
                this.body = None;
            }
            Poll::Pending => {}
        }
        result
    }

    fn is_end_stream(&self) -> bool {
        self.body.as_ref().is_none_or(|it| it.is_end_stream())
    }
}

pub(crate) fn late() -> Status {
    Status::deadline_exceeded("the time of this call is over")
}

pub(crate) fn signed_out() -> Status {
    Status::unauthenticated("the sign-in has ended")
}

/// Holds the rest of an answer to the deadline, and lets `ending` see how it ends.
pub(crate) fn follow(answer: Response<Body>, deadline: Deadline, held: Held, mut ending: Ending) -> Response<Body> {
    if let Some(code) = code(answer.headers()) {
        ending.code = Some(code);
        return answer;
    }
    if !answer.status().is_success() {
        // What `tonic` makes of an answer of something that does not speak gRPC, such as a proxy.
        ending.code = Some(match answer.status().as_u16() {
            400 => Code::Internal,
            401 => Code::Unauthenticated,
            403 => Code::PermissionDenied,
            404 => Code::Unimplemented,
            429 | 502..=504 => Code::Unavailable,
            _ => Code::Unknown,
        });
        return answer;
    }
    answer.map(|body| {
        let clock = Box::pin(sleep_until(deadline.0.into()));
        Body::new(Timed { body: Some(body), clock, deadline, held, has_answered: false, ending })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    #[test]
    fn a_method_that_does_not_exist_is_no_label() {
        let (say, other) = ("talk.v1.Talk/Say", "talk.v1.Talk/Say1234");
        assert_eq!((label(say, Code::Internal, None), label(other, Code::Unimplemented, None)), (say, "_OTHER"));
        // Without a sign-in, `tonic` was not asked.
        let methods = Methods::default();
        let first = Known::new(&methods);
        assert_eq!(label(say, Code::Unauthenticated, Some(&first)), "_OTHER");
        first.asked.store(true, Ordering::Relaxed);
        assert_eq!(label(say, Code::Internal, Some(&first)), say);
        let second = Known::new(&methods);
        assert_eq!(label(say, Code::Unauthenticated, Some(&second)), say);
        assert_eq!(label(other, Code::Unauthenticated, Some(&second)), "_OTHER");
        assert_eq!(methods.0.read().unwrap().len(), 1);
    }

    /// Always has the next message at hand.
    struct Endless;

    impl http_body::Body for Endless {
        type Data = Bytes;
        type Error = Status;

        fn poll_frame(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Status>>> {
            Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(b"m")))))
        }
    }

    #[tokio::test]
    async fn an_answer_that_never_pauses_ends_with_the_sign_in() {
        let ending = Ending {
            metric: &measure::GRPC_SERVED,
            span: Span::none(),
            method: "talk.v1.Talk/Count".into(),
            known: None,
            address: None,
            begin: Instant::now(),
            code: None,
        };
        let held = Held::new(Some(time::Instant::now()), None);
        let deadline = Deadline(Instant::now() + std::time::Duration::from_secs(60));
        let mut body = follow(Response::new(Body::new(Endless)), deadline, held, ending).into_body();
        time::sleep(std::time::Duration::from_millis(20)).await;
        // The first may be the only one of a call whose work is done.
        assert!(body.frame().await.unwrap().unwrap().is_data());
        let end = body.frame().await.unwrap().unwrap().into_trailers().unwrap();
        assert_eq!(code(&end), Some(Code::Unauthenticated));
        assert!(body.frame().await.is_none());
    }
}
