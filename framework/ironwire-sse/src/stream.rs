//! The body of an answer that goes on, and the work that makes it.

use crate::Event;
use bytes::Bytes;
use http_body::Frame;
use ironwire_web::BoxError;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{Instant, Sleep, sleep};

pub(crate) type Later<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// The client is gone. The work is dropped where it waits then, so only another task sees this.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gone;

impl fmt::Display for Gone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the client is gone")
    }
}

impl std::error::Error for Gone {}

/// Sends events to one client.
#[derive(Clone, Debug)]
pub struct Sender(mpsc::Sender<Bytes>);

impl Sender {
    /// Waits as long as the client does not read, up to `WRITE_TIMEOUT_SECONDS`. So nothing piles up.
    pub async fn send(&self, event: Event) -> Result<(), Gone> {
        self.send_bytes(event.into_bytes()).await
    }

    pub(crate) async fn send_bytes(&self, bytes: Bytes) -> Result<(), Gone> {
        self.0.send(bytes).await.map_err(|_| Gone)
    }
}

/// Runs the work while the server asks for more. No task of its own: once the server drops it, all of it is gone.
pub(crate) struct Stream {
    work: Option<Later<Result<(), BoxError>>>,
    failed: Option<BoxError>,
    parts: mpsc::Receiver<Bytes>,
    /// Sends a line that means nothing after so long without another.
    beat: Option<(Duration, Pin<Box<Sleep>>)>,
    /// Done when the stream has to end.
    end: Later<()>,
}

impl Stream {
    pub fn new<F>(beat: Option<Duration>, end: Later<()>, work: impl FnOnce(Sender) -> F) -> Stream
    where
        F: Future<Output = Result<(), BoxError>> + Send + 'static,
    {
        let (sender, parts) = mpsc::channel(1);
        let beat = beat.map(|it| (it, Box::pin(sleep(it))));
        Stream { work: Some(Box::pin(work(Sender(sender)))), failed: None, parts, beat, end }
    }

    fn poll_work(&mut self, cx: &mut Context<'_>) {
        let Some(work) = &mut self.work else { return };
        // A panic here would end the connection, with all else that is on it.
        let result = match catch_unwind(AssertUnwindSafe(|| work.as_mut().poll(cx))) {
            Ok(Poll::Pending) => return,
            Ok(Poll::Ready(it)) => it,
            Err(_) => Err("the work of a stream of events panicked".into()),
        };
        self.work = None;
        self.failed = result.err();
    }
}

impl http_body::Body for Stream {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = &mut *self;
        if this.end.as_mut().poll(cx).is_ready() {
            this.work = None;
            this.failed = None;
            this.parts.close();
            while this.parts.try_recv().is_ok() {}
            // It must not be asked again.
            this.end = Box::pin(std::future::pending());
            return Poll::Ready(None);
        }
        this.poll_work(cx);
        let part = match this.parts.try_recv() {
            Ok(it) => Some(it),
            // Another task can still have the sender. Without the work, nobody waits for it.
            Err(_) if this.work.is_none() => return Poll::Ready(this.failed.take().map(Err)),
            Err(_) => match this.parts.poll_recv(cx) {
                Poll::Ready(it) => it,
                Poll::Pending => None,
            },
        };
        if let Some((every, clock)) = &mut this.beat {
            if part.is_some() {
                clock.as_mut().reset(Instant::now() + *every);
            } else if clock.as_mut().poll(cx).is_ready() {
                clock.as_mut().reset(Instant::now() + *every);
                return Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(b":\n\n")))));
            }
        }
        match part {
            Some(it) => Poll::Ready(Some(Ok(Frame::data(it)))),
            None => Poll::Pending,
        }
    }
}
