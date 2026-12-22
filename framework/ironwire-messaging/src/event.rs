//! What goes from one service to others.

use async_nats::header::NATS_MESSAGE_ID;
use ironwire_web::{AppError, Bytes, HeaderMap, HeaderName, HeaderValue};
use serde::de::DeserializeOwned;
use std::fmt;

/// The header with the ID. `Nats-Msg-Id` has it too, but is another one for an
/// event that was given up, since each consumer can give it up.
const EVENT_ID: &str = "Event-Id";

/// Something that happened.
#[derive(Clone)]
pub struct Event {
    /// The same whenever this event is delivered.
    pub id: String,
    /// What happened, such as `orders.placed`.
    pub subject: String,
    /// JSON, if `publish` has sent it.
    pub data: Bytes,
    /// `traceparent` and `tracestate`.
    pub(crate) trace: HeaderMap,
}

/// Without the data, which can be personal.
impl fmt::Debug for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Event").field("id", &self.id).field("subject", &self.subject).finish_non_exhaustive()
    }
}

/// Whether this can be one part of a subject, or a name.
pub(crate) fn is_word(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|it| it.is_ascii_alphanumeric() || it == b'_' || it == b'-')
}

impl Event {
    /// The data, from JSON.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, AppError> {
        // Without the text of the error, which can have a part of the data.
        serde_json::from_slice(&self.data).map_err(|it| {
            let (line, column) = (it.line(), it.column());
            AppError::internal(format!("the data is not the JSON expected, at line {line} column {column}"))
        })
    }

    /// The headers of its message. `unique` lets NATS know that it has it already.
    pub(crate) fn headers(&self, unique: &str) -> async_nats::HeaderMap {
        let mut headers = async_nats::HeaderMap::new();
        headers.insert(NATS_MESSAGE_ID, unique);
        headers.insert(EVENT_ID, self.id.as_str());
        for (name, value) in &self.trace {
            headers.insert(name.as_str(), value.to_str().unwrap_or_default());
        }
        headers
    }

    /// From a message in this stream. None if it is not one of `publish`.
    pub(crate) fn read(message: &async_nats::Message, stream: &str) -> Option<Event> {
        let headers = message.headers.as_ref()?;
        let subject = message.subject.as_str().strip_prefix(stream)?.strip_prefix('.')?;
        let id = headers.get(EVENT_ID)?.as_str();
        let mut trace = HeaderMap::new();
        for name in ["traceparent", "tracestate"] {
            if let Some(value) = headers.get(name).and_then(|it| HeaderValue::from_str(it.as_str()).ok()) {
                trace.insert(HeaderName::from_static(name), value);
            }
        }
        // An ID that PostgreSQL cannot store would never be handled.
        let is_id = !id.is_empty() && id.len() <= 200 && id.bytes().all(|it| it.is_ascii_graphic());
        is_id.then(|| Event { id: id.into(), subject: subject.into(), data: message.payload.clone(), trace })
    }
}
