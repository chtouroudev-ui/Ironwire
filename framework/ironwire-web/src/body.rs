//! The body of a request or a response.

use crate::connection::try_later;
use crate::{AppError, BoxError};
use bytes::{Buf, Bytes, BytesMut};
use http_body::{Frame, SizeHint};
use std::any::Any;
use std::future::poll_fn;
use std::pin::Pin;
use std::task::{Context, Poll};

type Stream = Pin<Box<dyn http_body::Body<Data = Bytes, Error = BoxError> + Send>>;

/// Bytes in memory, or a stream of them.
///
/// The body of a request is in memory: a handler runs once the whole request
/// has arrived. A middleware can make it a stream, for example to decompress
/// it, and a route that is `streamed` gets one. The body of a response
/// can be either. Trailers at its end are sent over HTTP/2 and HTTP/3.
#[derive(Default)]
pub struct Body(Kind);

enum Kind {
    Full(Bytes),
    Stream(Stream),
    /// Nothing: an argument of the handler has taken it.
    Taken,
}

impl Default for Kind {
    fn default() -> Kind {
        Kind::Full(Bytes::new())
    }
}

/// A body ends with this error if `MAX_BODIES_BYTES` is reached, so that nobody takes it for a client that is gone.
#[doc(hidden)]
#[derive(Debug)]
pub struct NoRoom;

impl std::fmt::Display for NoRoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MAX_BODIES_BYTES is reached")
    }
}

impl std::error::Error for NoRoom {}

/// The answer to a request whose body ended with this error: a 503 if there was no room for it, and else a 400 with this
/// detail.
#[doc(hidden)]
pub fn broken(error: BoxError, detail: &'static str) -> AppError {
    if error.is::<NoRoom>() {
        return try_later("MAX_BODIES_BYTES is reached");
    }
    AppError::bad_request(detail).with_cause(error)
}

/// Why a body could not be collected.
pub(crate) enum CollectError {
    TooLarge,
    Failed(BoxError),
}

impl Body {
    /// A body that is a stream of frames.
    pub fn new<B>(body: B) -> Body
    where
        B: http_body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<BoxError>,
    {
        // Most bodies that come back from a middleware are ours, unchanged.
        let mut body = Some(body);
        if let Some(ours) = (&mut body as &mut dyn Any).downcast_mut::<Option<Body>>() {
            return ours.take().unwrap();
        }
        Body(Kind::Stream(Box::pin(MapError(Box::pin(body.unwrap())))))
    }

    /// The body, which is none for who comes next.
    pub(crate) fn take(&mut self) -> Body {
        std::mem::replace(self, Body::taken())
    }

    pub(crate) fn taken() -> Body {
        Body(Kind::Taken)
    }

    /// Whether an argument of the handler has taken it. Then it says nothing about what was sent.
    #[doc(hidden)]
    pub fn is_taken(&self) -> bool {
        matches!(self.0, Kind::Taken)
    }

    /// The bytes, if they are all in memory.
    pub(crate) fn full(&self) -> Option<&Bytes> {
        static NONE: Bytes = Bytes::new();
        match &self.0 {
            Kind::Full(bytes) => Some(bytes),
            Kind::Taken => Some(&NONE),
            Kind::Stream(_) => None,
        }
    }

    /// The next bytes of a stream, or its trailers.
    #[cfg(feature = "http2")]
    pub(crate) async fn frame(&mut self) -> Option<Result<Frame<Bytes>, BoxError>> {
        poll_fn(|cx| http_body::Body::poll_frame(Pin::new(&mut *self), cx)).await
    }

    /// The next bytes of a stream. Trailers are left out.
    pub(crate) async fn next(&mut self) -> Option<Result<Bytes, BoxError>> {
        loop {
            match poll_fn(|cx| http_body::Body::poll_frame(Pin::new(&mut *self), cx)).await? {
                Ok(frame) => {
                    if let Ok(data) = frame.into_data() {
                        return Some(Ok(data));
                    }
                }
                Err(error) => return Some(Err(error)),
            }
        }
    }

    /// All the bytes, unless there are more than `limit`.
    pub(crate) async fn collect(mut self, limit: usize) -> Result<Bytes, CollectError> {
        if let Kind::Full(bytes) = self.0 {
            return if bytes.len() <= limit { Ok(bytes) } else { Err(CollectError::TooLarge) };
        }
        let mut all = BytesMut::new();
        while let Some(data) = self.next().await {
            let data = data.map_err(CollectError::Failed)?;
            if data.len() > limit - all.len() {
                return Err(CollectError::TooLarge);
            }
            all.extend_from_slice(&data);
        }
        Ok(all.freeze())
    }
}

impl http_body::Body for Body {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        match &mut self.0 {
            Kind::Full(bytes) if bytes.has_remaining() => Poll::Ready(Some(Ok(Frame::data(std::mem::take(bytes))))),
            Kind::Full(_) | Kind::Taken => Poll::Ready(None),
            Kind::Stream(stream) => stream.as_mut().poll_frame(cx),
        }
    }

    fn is_end_stream(&self) -> bool {
        match &self.0 {
            Kind::Full(bytes) => bytes.is_empty(),
            Kind::Taken => true,
            Kind::Stream(stream) => stream.is_end_stream(),
        }
    }

    fn size_hint(&self) -> SizeHint {
        match &self.0 {
            Kind::Full(bytes) => SizeHint::with_exact(bytes.len() as u64),
            Kind::Taken => SizeHint::with_exact(0),
            Kind::Stream(stream) => stream.size_hint(),
        }
    }
}

struct MapError<B>(Pin<Box<B>>);

impl<B> http_body::Body for MapError<B>
where
    B: http_body::Body<Data = Bytes>,
    B::Error: Into<BoxError>,
{
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        self.0.as_mut().poll_frame(cx).map_err(Into::into)
    }

    fn is_end_stream(&self) -> bool {
        self.0.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.0.size_hint()
    }
}

impl From<Bytes> for Body {
    fn from(bytes: Bytes) -> Body {
        Body(Kind::Full(bytes))
    }
}

impl From<Vec<u8>> for Body {
    fn from(bytes: Vec<u8>) -> Body {
        Bytes::from(bytes).into()
    }
}

impl From<String> for Body {
    fn from(text: String) -> Body {
        Bytes::from(text).into()
    }
}

impl From<&'static str> for Body {
    fn from(text: &'static str) -> Body {
        Bytes::from_static(text.as_bytes()).into()
    }
}

impl std::fmt::Debug for Body {
    /// Only its length: a body can hold what must not be in a log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Kind::Full(bytes) => write!(f, "Body({} bytes)", bytes.len()),
            Kind::Taken => f.write_str("Body(taken)"),
            Kind::Stream(_) => f.write_str("Body(stream)"),
        }
    }
}
