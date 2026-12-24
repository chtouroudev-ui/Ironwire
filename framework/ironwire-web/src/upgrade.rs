//! Leaves HTTP on a connection, for another protocol such as WebSocket.

use crate::server::{Counted, Shared, Stage};
use crate::{Body, Response};
use bytes::{Buf, Bytes};
use http::{HeaderValue, StatusCode, header};
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

pub(crate) type Work = Box<dyn FnOnce(Upgraded) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

/// What a response with the status 101 leaves the connection to. In the extensions of
/// a response, which have to be `Clone`: only the first who takes it has it.
#[derive(Clone)]
struct Next(Arc<Mutex<Option<Work>>>);

/// A connection that has left HTTP. It keeps its place among `MAX_CONNECTIONS`, and no
/// time limit of the server counts for it any more.
pub struct Upgraded {
    io: Box<dyn Io>,
    /// What the client sent right after its request.
    early: Bytes,
    shared: Arc<Shared>,
}

impl Upgraded {
    /// Done once the server is stopping. What is not over `SHUTDOWN_TIMEOUT_SECONDS` later
    /// is cut.
    pub fn stopping(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut stage = self.shared.stage.subscribe();
        async move {
            let _ = stage.wait_for(|it| *it == Stage::Closing).await;
        }
    }

    /// `WRITE_TIMEOUT_SECONDS`: how long to wait for a client that does not read.
    pub fn write_timeout(&self) -> Duration {
        self.shared.config.write_timeout
    }
}

impl AsyncRead for Upgraded {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if self.early.is_empty() {
            return Pin::new(&mut self.io).poll_read(cx, buffer);
        }
        let count = self.early.len().min(buffer.remaining());
        buffer.put_slice(&self.early[..count]);
        self.early.advance(count);
        if self.early.is_empty() {
            // Let go of its room.
            self.early = Bytes::new();
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Upgraded {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

/// A 101 that says that the connection speaks `protocol` from now on, and lets `work`
/// do that. The connection ends with `work`.
///
/// Only for a request of HTTP/1.1 that asks for it: check that before. If a middleware
/// answers with another status, `work` is dropped.
pub fn switch<F>(protocol: &'static str, work: impl FnOnce(Upgraded) -> F + Send + 'static) -> Response
where
    F: Future<Output = ()> + Send + 'static,
{
    let mut response = Response::new(Body::default());
    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    response.headers_mut().insert(header::UPGRADE, HeaderValue::from_static(protocol));
    let work: Work = Box::new(move |io| Box::pin(work(io)));
    response.extensions_mut().insert(Next(Arc::new(Mutex::new(Some(work)))));
    response
}

/// Whether browsers reach the application with HTTPS, for a request with these extensions.
/// None if nobody has said so: the server has no certificate, and no `Config::app_url`.
#[doc(hidden)]
pub fn is_https(extensions: &http::Extensions) -> Option<bool> {
    extensions.get::<crate::server::Context>()?.is_https()
}

/// The work of a response, unless a middleware has made another one of it.
pub(crate) fn take(response: &mut Response) -> Option<Work> {
    let Next(work) = response.extensions_mut().remove()?;
    if response.status() != StatusCode::SWITCHING_PROTOCOLS {
        return None;
    }
    work.lock().unwrap_or_else(|it| it.into_inner()).take()
}

pub(crate) async fn leave<I>(io: I, early: Bytes, shared: Arc<Shared>, work: Work)
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let _open = Counted::new(&shared, |it| &it.upgraded);
    let early = if early.is_empty() { Bytes::new() } else { early };
    let upgraded = Upgraded { io: Box::new(io), early, shared };
    work(upgraded).await;
}
