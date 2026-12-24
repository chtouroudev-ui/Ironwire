//! The body of a request that its handler reads while the client sends it, for the versions of HTTP in which
//! one task has the whole connection or stream: that task reads as much as the handler asks for.

use crate::{Body, BoxError, Bytes};
use http_body::Frame;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

#[derive(Default)]
struct State {
    /// For the handler.
    next: Option<Result<Bytes, BoxError>>,
    is_wanted: bool,
    /// Nothing comes after `next`.
    is_over: bool,
    /// The handler has let go of the body.
    is_unread: bool,
    handler: Option<Waker>,
    feeder: Option<Waker>,
}

#[derive(Default)]
struct Pipe(Mutex<State>);

impl Pipe {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The side of the connection.
pub(crate) struct Feeder(Arc<Pipe>);

/// The side of the handler.
struct Reader(Arc<Pipe>);

pub(crate) fn pipe() -> (Feeder, Body) {
    let pipe = Arc::new(Pipe::default());
    (Feeder(pipe.clone()), Body::new(Reader(pipe)))
}

impl Feeder {
    /// Done when the handler waits for more. Never if it has had all, or does not want any more.
    pub fn poll_wanted(&self, cx: &mut Context<'_>) -> Poll<()> {
        let mut state = self.0.state();
        if state.is_wanted && !state.is_over && !state.is_unread {
            return Poll::Ready(());
        }
        state.feeder = Some(cx.waker().clone());
        Poll::Pending
    }

    pub fn give(&self, bytes: Bytes) {
        self.set(Some(Ok(bytes)), false);
    }

    /// The body is complete.
    pub fn end(&self) {
        self.set(None, true);
    }

    pub fn fail(&self, error: impl Into<BoxError>) {
        self.set(Some(Err(error.into())), true);
    }

    fn set(&self, next: Option<Result<Bytes, BoxError>>, is_over: bool) {
        let mut state = self.0.state();
        state.next = state.next.take().or(next);
        state.is_wanted = false;
        state.is_over = is_over;
        if let Some(waker) = state.handler.take() {
            waker.wake();
        }
    }
}

impl Drop for Feeder {
    fn drop(&mut self) {
        let is_over = self.0.state().is_over;
        if !is_over {
            self.fail("the rest of the body was not read");
        }
    }
}

impl http_body::Body for Reader {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let mut state = self.0.state();
        if let Some(next) = state.next.take() {
            return Poll::Ready(Some(next.map(Frame::data)));
        }
        if state.is_over {
            return Poll::Ready(None);
        }
        state.is_wanted = true;
        state.handler = Some(cx.waker().clone());
        if let Some(waker) = state.feeder.take() {
            waker.wake();
        }
        Poll::Pending
    }

    fn is_end_stream(&self) -> bool {
        let state = self.0.state();
        state.is_over && state.next.is_none()
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.is_unread = true;
        state.next = None;
    }
}
