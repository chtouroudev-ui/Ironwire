//! What a client sends, held to limits before anything decodes it.

use crate::ending::signed_out;
use crate::server::Limits;
use bytes::Bytes;
use http_body::Frame;
use ironwire_web::{Body, NoRoom, Room};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, ready};
use tokio::time::{Instant, Sleep, sleep_until};
use tonic::Status;

fn no_room() -> Status {
    Status::unavailable("there is no room for this message now")
}

/// The compression flag and the length of a message, before each.
const HEAD: usize = 5;

/// The body of a call: messages, each with its head. Follows them, and ends the body if one is too long, if
/// it takes too long to arrive, if there is no room for it, or if whoever sends it is no longer signed in. `tonic` sees
/// to one that ends in the middle, and asks for nothing after an error.
pub(crate) struct Messages {
    body: Body,
    limits: Limits,
    room: Option<Room>,
    /// The most bytes that `tonic` had at once. It never gives that memory back before the call is over, and the
    /// one message of a call that is no stream is with its handler then.
    counted: usize,
    /// Set once somebody asks for the messages: the method exists.
    asked: Arc<AtomicBool>,
    head: [u8; HEAD],
    /// How much of the head is there.
    count: usize,
    /// The length of the message after its head, and what is left of it.
    length: usize,
    left: usize,
    /// Until when the message that has begun has to be complete.
    due: Option<Pin<Box<Sleep>>>,
    /// Until when the client is signed in.
    ends: Option<Pin<Box<Sleep>>>,
}

impl Messages {
    pub fn new(body: Body, limits: Limits, room: Option<Room>, ends: Option<Instant>, asked: Arc<AtomicBool>) -> Messages {
        let ends = ends.map(|it| Box::pin(sleep_until(it)));
        Messages { body, limits, room, counted: 0, asked, head: [0; HEAD], count: 0, length: 0, left: 0, due: None, ends }
    }

    /// What is there of a message that is not complete.
    fn begun(&self) -> usize {
        if self.left > 0 { HEAD + self.length - self.left } else { self.count }
    }

    fn see(&mut self, all: &[u8]) -> Result<(), Status> {
        // `tonic` has decoded all that was complete before it asks for more.
        let held = self.begun() + all.len();
        let mut bytes = all;
        while !bytes.is_empty() {
            if self.left > 0 {
                let taken = self.left.min(bytes.len());
                self.left -= taken;
                bytes = &bytes[taken..];
            } else {
                let taken = (HEAD - self.count).min(bytes.len());
                self.head[self.count..][..taken].copy_from_slice(&bytes[..taken]);
                self.count += taken;
                bytes = &bytes[taken..];
                if self.count < HEAD {
                    break;
                }
                self.count = 0;
                let [_, length @ ..] = self.head;
                self.length = u32::from_be_bytes(length) as usize;
                self.left = self.length;
                if self.length > self.limits.max_message {
                    let (length, most) = (self.length, self.limits.max_message);
                    return Err(Status::resource_exhausted(format!("a message of {length} bytes, and {most} are the most")));
                }
            }
            if self.left == 0 && self.count == 0 {
                // It is complete, and the next one has its own time, also if it begins in these bytes.
                self.due = None;
            }
        }
        // Only what has arrived: what a head says costs its sender nothing.
        if let Some(more) = held.checked_sub(self.counted).filter(|it| *it > 0) {
            self.counted = held;
            if self.room.as_ref().is_some_and(|it| !it.add(more)) {
                return Err(no_room());
            }
        }
        if self.begun() > 0 && self.due.is_none() {
            self.due = Some(Box::pin(sleep_until(Instant::now() + self.limits.message_timeout)));
        }
        Ok(())
    }
}

impl http_body::Body for Messages {
    type Data = Bytes;
    type Error = Status;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Status>>> {
        self.asked.store(true, Ordering::Relaxed);
        if self.ends.as_mut().is_some_and(|it| it.as_mut().poll(cx).is_ready()) {
            return Poll::Ready(Some(Err(signed_out())));
        }
        let result = match Pin::new(&mut self.body).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => frame.data_ref().map_or(Ok(()), |it| self.see(it)).map(|()| frame),
            Poll::Ready(Some(Err(error))) if error.is::<NoRoom>() => Err(no_room()),
            // The client has taken the call back, or is gone. Not `cancelled`: `tonic` would tell the handler that
            // the messages are complete.
            Poll::Ready(Some(Err(_))) => Err(Status::aborted("the client is gone")),
            Poll::Ready(None) => return Poll::Ready(None),
            Poll::Pending => {
                let Some(due) = &mut self.due else { return Poll::Pending };
                ready!(due.as_mut().poll(cx));
                Err(Status::deadline_exceeded("a message came too slowly"))
            }
        };
        Poll::Ready(Some(result))
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body::Body as _;
    use ironwire_web::BoxError;
    use std::future::poll_fn;
    use std::time::Duration;

    struct Broken(Option<BoxError>);

    impl http_body::Body for Broken {
        type Data = Bytes;
        type Error = BoxError;

        fn poll_frame(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
            Poll::Ready(self.0.take().map(Err))
        }
    }

    /// `tonic` takes `Cancelled` for the end of the messages, and a handler would do its work with half of them.
    #[tokio::test]
    async fn a_client_that_is_gone_has_not_sent_all() {
        let time = Duration::from_secs(1);
        let limits = Limits { max_message: 10, message_timeout: time, longest_call: time };
        let gone = std::io::Error::from(std::io::ErrorKind::ConnectionReset).into();
        for (error, code) in [(gone, tonic::Code::Aborted), (NoRoom.into(), tonic::Code::Unavailable)] {
            let mut messages = Messages::new(Body::new(Broken(Some(error))), limits, None, None, Arc::default());
            let error = poll_fn(|cx| Pin::new(&mut messages).poll_frame(cx)).await.unwrap().unwrap_err();
            assert_eq!(error.code(), code);
        }
    }
}
