//! Where a tracer meets the crates that send and receive requests and messages.
//!
//! `ironwire-telemetry` sets one. Without it, these functions do nothing, so
//! that nobody else has to know whether there is one.

use http::HeaderMap;
use std::sync::{Arc, OnceLock};
use tracing::Span;

/// How a trace goes from one service to another, in headers.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct Tracer {
    /// Writes the trace context of a span.
    pub inject: fn(&Span, &mut HeaderMap),
    /// Makes a span, which has just been made, part of the trace in the headers.
    pub adopt: fn(&Span, &HeaderMap),
}

static TRACER: OnceLock<Tracer> = OnceLock::new();

/// Sets the tracer of this program. False if there is one already.
#[doc(hidden)]
pub fn set_tracer(tracer: Tracer) -> bool {
    TRACER.set(tracer).is_ok()
}

/// Replaces the trace context in the headers by that of a span, if it has one.
#[doc(hidden)]
pub fn inject(span: &Span, headers: &mut HeaderMap) {
    if let Some(tracer) = TRACER.get() {
        (tracer.inject)(span, headers);
    }
}

/// Makes a span part of the trace in the headers, if there is one. Before
/// anything enters the span.
#[doc(hidden)]
pub fn adopt(span: &Span, headers: &HeaderMap) {
    if let Some(tracer) = TRACER.get() {
        (tracer.adopt)(span, headers);
    }
}

/// A middleware that wants to know the route of a request puts one in its
/// extensions, and keeps a clone.
#[derive(Clone, Debug, Default)]
pub struct RouteName(Arc<OnceLock<Arc<str>>>);

impl RouteName {
    /// The pattern of the route, such as `/items/:id`, once the request is
    /// answered. None if there is no such route.
    pub fn get(&self) -> Option<&str> {
        self.0.get().map(|it| &**it)
    }

    pub(crate) fn set(&self, pattern: &Arc<str>) {
        let _ = self.0.set(pattern.clone());
    }
}
