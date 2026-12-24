//! What a client sends, held to limits before anything decodes it.

use bytes::Bytes;
use http_body::Frame;
use ironwire_web::{Body, Room};
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::time::{Instant, Sleep, sleep_until};
use tonic::Status;

/// The compression flag and the length of a message, before each.
const HEAD: usize = 5;

/// The body of a call: messages, each with its head. Follows them, and ends the body if one is too long, if
/// it takes too long to arrive, or if there is no room for it. `tonic` sees to one that ends in the middle, and
/// asks for nothing after an error.
pub(crate) struct Messages {
    pub body: Body,
    pub room: Option<Room>,
    pub most: usize,
    pub longest: Duration,
    head: [u8; HEAD],
    /// How much of the head is there.
    count: usize,
    /// What is left of the message after its head.
    left: usize,
    /// Until when the message that has begun has to be complete.
    due: Option<Pin<Box<Sleep>>>,
}

impl Messages {
    pub fn new(body: Body, room: Option<Room>, most: usize, longest: Duration) -> Messages {
        Messages { body, room, most, longest, head: [0; HEAD], count: 0, left: 0, due: None }
    }

    fn see(&mut self, mut bytes: &[u8]) -> Result<(), Status> {
        // How much of the messages in `bytes` nobody has decoded yet.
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
                self.left = u32::from_be_bytes(length) as usize;
                if self.left > self.most {
                    let (length, most) = (self.left, self.most);
                    return Err(Status::resource_exhausted(format!("a message of {length} bytes, and {most} are the most")));
                }
                // The one before it is with the handler now.
                if self.room.as_ref().is_some_and(|it| !it.hold(self.left)) {
                    return Err(Status::unavailable("there is no room for this message now"));
                }
            }
            if self.left == 0 && self.count == 0 {
                // It is complete, and the next one has its own time, also if it begins in these bytes.
                self.due = None;
            }
        }
        if (self.left > 0 || self.count > 0) && self.due.is_none() {
            self.due = Some(Box::pin(sleep_until(Instant::now() + self.longest)));
        }
        Ok(())
    }
}

impl http_body::Body for Messages {
    type Data = Bytes;
    type Error = Status;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Status>>> {
        let result = match Pin::new(&mut self.body).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => frame.data_ref().map_or(Ok(()), |it| self.see(it)).map(|()| frame),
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
    use std::future::poll_fn;

    struct Broken;

    impl http_body::Body for Broken {
        type Data = Bytes;
        type Error = std::io::Error;

        fn poll_frame(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
            Poll::Ready(Some(Err(std::io::ErrorKind::ConnectionReset.into())))
        }
    }

    /// `tonic` takes `Cancelled` for the end of the messages, and a handler would do its work with half of them.
    #[tokio::test]
    async fn a_client_that_is_gone_has_not_sent_all() {
        let mut messages = Messages::new(Body::new(Broken), None, 10, Duration::from_secs(1));
        let error = poll_fn(|cx| Pin::new(&mut messages).poll_frame(cx)).await.unwrap().unwrap_err();
        assert_eq!(error.code(), tonic::Code::Aborted);
    }
}
