//! What happens to an answer until its last trailer: its deadline, and how the call has ended.

use crate::deadline::Deadline;
use bytes::Bytes;
use http::{HeaderMap, Response};
use http_body::Frame;
use ironwire_web::measure::{self, Metric};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;
use tokio::time::{Sleep, sleep_until};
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

/// What the metrics call a method. Nobody can fill them with names of some that do not exist.
fn label(method: &str, code: Code) -> &str {
    if code == Code::Unimplemented { "_OTHER" } else { method }
}

/// One call. Ends its span and measures it when it is dropped, however it ended.
pub(crate) struct Ending {
    pub metric: &'static Metric,
    pub span: Span,
    /// The label of its method.
    pub method: String,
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
        let mut labels =
            vec![("rpc.system.name", "grpc"), ("rpc.method", label(&self.method, code)), ("rpc.response.status_code", name(code))];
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
    ending: Ending,
}

impl http_body::Body for Timed {
    type Data = Bytes;
    type Error = Status;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Status>>> {
        let this = &mut *self;
        let Some(body) = &mut this.body else { return Poll::Ready(None) };
        // The clock first, or a stream that never pauses would not end.
        if this.clock.as_mut().poll(cx).is_ready() {
            this.body = None;
            this.ending.code = Some(Code::DeadlineExceeded);
            let mut trailers = HeaderMap::new();
            let _ = late().add_header(&mut trailers);
            return Poll::Ready(Some(Ok(Frame::trailers(trailers))));
        }
        let _entered = this.ending.span.enter();
        // What a handler calls while it makes the next message waits no longer than its own client.
        let result = this.deadline.sync_scope(|| Pin::new(body).poll_frame(cx));
        drop(_entered);
        match &result {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(trailers) = frame.trailers_ref() {
                    this.ending.code = Some(code(trailers).unwrap_or(Code::Unknown));
                    this.body = None;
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

/// Holds the rest of an answer to the deadline, and lets `ending` see how it ends.
pub(crate) fn follow(answer: Response<Body>, deadline: Deadline, mut ending: Ending) -> Response<Body> {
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
        Body::new(Timed { body: Some(body), clock, deadline, ending })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_method_that_does_not_exist_is_no_label() {
        assert_eq!(label("talk.v1.Talk/Say", Code::Internal), "talk.v1.Talk/Say");
        assert_eq!(label("talk.v1.Talk/Say1234", Code::Unimplemented), "_OTHER");
    }
}
