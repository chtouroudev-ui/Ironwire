//! What goes from a request to the requests that it causes.

use http::{HeaderMap, HeaderName, HeaderValue, header};
use ironwire_web::{FromRequest, Request, RequestId};
use std::convert::Infallible;
use std::fmt;

const TRACEPARENT: HeaderName = HeaderName::from_static("traceparent");
const TRACESTATE: HeaderName = HeaderName::from_static("tracestate");
const REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

/// Who caused a request to another service: an argument for a handler, to give
/// to `Call::caller`.
///
/// It has the trace context (`traceparent` and `tracestate` of W3C), the ID of
/// the request, and `Authorization`, which only the services in
/// `ClientConfig::forward_auth_to` get. Cookies are not in it.
#[derive(Clone)]
pub struct Caller {
    pub(crate) authorization: Option<HeaderValue>,
    pub(crate) trace: HeaderMap,
}

/// Without what is secret.
impl fmt::Debug for Caller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Caller").field("trace", &self.trace).finish_non_exhaustive()
    }
}

impl Caller {
    /// From the headers of a request.
    pub fn from_headers(headers: &HeaderMap) -> Caller {
        let only = |name| {
            let mut values = headers.get_all(name).iter();
            values.next().filter(|_| values.next().is_none()).cloned()
        };
        let mut trace = HeaderMap::new();
        if let Some(parent) = only(TRACEPARENT).filter(|it| is_traceparent(it.as_bytes())) {
            trace.insert(TRACEPARENT, parent);
            for state in headers.get_all(TRACESTATE) {
                trace.append(TRACESTATE, state.clone());
            }
        }
        let mut authorization = only(header::AUTHORIZATION);
        if let Some(value) = &mut authorization {
            value.set_sensitive(true);
        }
        Caller { authorization, trace }
    }
}

impl Caller {
    /// For `ironwire-grpc`. The trace, and `Authorization` if it is asked for.
    #[doc(hidden)]
    pub fn headers(&self, with_authorization: bool) -> HeaderMap {
        let mut headers = self.trace.clone();
        if let Some(value) = self.authorization.clone().filter(|_| with_authorization) {
            headers.insert(header::AUTHORIZATION, value);
        }
        headers
    }
}

impl<S: Sync> FromRequest<S> for Caller {
    type Rejection = Infallible;

    async fn from_request(request: &mut Request, state: &S) -> Result<Caller, Infallible> {
        let mut caller = Caller::from_headers(request.headers());
        // There is one in every request that a server has read.
        if let Ok(id) = RequestId::from_request(request, state).await
            && let Ok(id) = HeaderValue::from_str(&id.0)
        {
            caller.trace.insert(REQUEST_ID, id);
        }
        Ok(caller)
    }
}

/// `version-trace-parent-flags`, in lower case hexadecimal. A later version can
/// have more after that.
fn is_traceparent(value: &[u8]) -> bool {
    let parts: Vec<&[u8]> = value.split(|it| *it == b'-').collect();
    let is_hex =
        |part: &[u8], length| part.len() == length && part.iter().all(|it| matches!(it, b'0'..=b'9' | b'a'..=b'f'));
    let is_id = |part, length| is_hex(part, length) && part.iter().any(|it| *it != b'0');
    let [version, trace, parent, flags, rest @ ..] = &parts[..] else { return false };
    is_hex(version, 2)
        && *version != b"ff"
        && is_id(trace, 32)
        && is_id(parent, 16)
        && is_hex(flags, 2)
        && (rest.is_empty() || *version != b"00")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traceparents() {
        let good = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        assert!(is_traceparent(good.as_bytes()));
        assert!(is_traceparent(format!("01{}-more", &good[2..]).as_bytes()));
        let bad = [
            String::new(),
            good.to_uppercase(),
            format!("{good}-more"),
            format!("ff{}", &good[2..]),
            good.replace("4bf92f3577b34da6a3ce929d0e0e4736", &"0".repeat(32)),
            good.replace("00f067aa0ba902b7", &"0".repeat(16)),
            good[..54].to_string(),
            good.replace('-', "_"),
        ];
        for bad in bad {
            assert!(!is_traceparent(bad.as_bytes()), "{bad}");
        }
    }
}
