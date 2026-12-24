//! A connection that speaks WebSocket.

use futures_util::{SinkExt, StreamExt};
use ironwire_web::upgrade::Upgraded;
use ironwire_web::{BoxError, Bytes};
use std::fmt;
use std::pin::Pin;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep_until, timeout};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error, Message as Frame, error::ProtocolError};

/// How long to wait for the goodbye of the client, and then for it to hang up.
const GOODBYE: Duration = Duration::from_secs(1);
/// How many bytes of it to wait for.
const DRAIN: usize = 1 << 20;
/// Room for what is read or written at once, for each connection.
const ROOM: usize = 4 << 10;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub message: usize,
    pub idle: Duration,
    pub until: Option<Instant>,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { message: 64 << 10, idle: Duration::from_secs(30), until: None }
    }
}

/// What one side says to the other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Binary(Bytes),
}

impl From<String> for Message {
    fn from(text: String) -> Message {
        Message::Text(text)
    }
}

impl From<&str> for Message {
    fn from(text: &str) -> Message {
        Message::Text(text.to_string())
    }
}

impl From<Bytes> for Message {
    fn from(bytes: Bytes) -> Message {
        Message::Binary(bytes)
    }
}

impl From<Vec<u8>> for Message {
    fn from(bytes: Vec<u8>) -> Message {
        Message::Binary(bytes.into())
    }
}

/// Why a WebSocket ended without a goodbye.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WebSocketError {
    /// A message was longer than `max_message`.
    TooLong,
    /// The client does not keep to the protocol, or sent a text that is not UTF-8.
    Invalid,
    /// The connection is gone, or the client does not answer or read any more.
    Gone,
}

impl fmt::Display for WebSocketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            WebSocketError::TooLong => "a message of the client is too long",
            WebSocketError::Invalid => "the client sent what is no WebSocket",
            WebSocketError::Gone => "the client is gone",
        })
    }
}

impl std::error::Error for WebSocketError {}

struct Inner {
    stream: WebSocketStream<Upgraded>,
    stopping: Pin<Box<dyn Future<Output = ()> + Send>>,
    write_timeout: Duration,
    idle: Duration,
    until: Option<Instant>,
    /// When the client said something last, or was asked whether it is there.
    heard: Instant,
    asked: bool,
    /// Set once nothing more can be received or sent.
    over: Option<Result<(), WebSocketError>>,
    /// What to say at the end.
    goodbye: Option<(CloseCode, String)>,
}

/// A connection to one client. It is closed when this is dropped.
pub struct WebSocket {
    /// There until this is dropped.
    inner: Option<Box<Inner>>,
    /// Gets it back then, to say goodbye.
    back: Option<oneshot::Sender<Box<Inner>>>,
}

impl fmt::Debug for WebSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebSocket").field("over", &self.inner.as_ref().map(|it| it.over)).finish_non_exhaustive()
    }
}

impl Drop for WebSocket {
    fn drop(&mut self) {
        if let (Some(inner), Some(back)) = (self.inner.take(), self.back.take()) {
            let _ = back.send(inner);
        }
    }
}

impl Inner {
    fn end(&mut self, over: Result<(), WebSocketError>, goodbye: Option<CloseCode>) {
        self.over = Some(over);
        self.goodbye = goodbye.map(|it| (it, String::new()));
    }

    /// Ends it if whoever talks is no longer signed in.
    fn look_at_the_clock(&mut self) {
        if self.over.is_none() && self.until.is_some_and(|it| it <= Instant::now()) {
            self.over = Some(Ok(()));
            self.goodbye = Some((CloseCode::Policy, "the sign-in has ended".to_string()));
        }
    }

    async fn write(&mut self, frame: Frame) -> Result<(), WebSocketError> {
        self.look_at_the_clock();
        if self.over.is_some() {
            return Err(WebSocketError::Gone);
        }
        match timeout(self.write_timeout, self.stream.send(frame)).await {
            Ok(Ok(())) => Ok(()),
            _ => {
                self.end(Err(WebSocketError::Gone), None);
                Err(WebSocketError::Gone)
            }
        }
    }

    /// The next message. Between two waits, everything is in `self`, so that this can be
    /// dropped at any of them.
    async fn receive(&mut self) -> Result<Option<Message>, WebSocketError> {
        loop {
            self.look_at_the_clock();
            if self.over.is_some() {
                break;
            }
            let silent = self.heard + self.idle;
            let frame = tokio::select! {
                biased;
                () = &mut self.stopping => {
                    self.end(Ok(()), Some(CloseCode::Away));
                    break;
                }
                frame = self.stream.next() => frame,
                () = sleep_until(self.until.map_or(silent, |it| it.min(silent))) => {
                    if Instant::now() < silent {
                        continue;
                    }
                    if self.asked {
                        self.end(Err(WebSocketError::Gone), None);
                        break;
                    }
                    (self.asked, self.heard) = (true, Instant::now());
                    self.write(Frame::Ping(Bytes::new())).await?;
                    continue;
                }
            };
            (self.asked, self.heard) = (false, Instant::now());
            match frame {
                Some(Ok(Frame::Text(text))) => return Ok(Some(Message::Text(text.as_str().to_string()))),
                Some(Ok(Frame::Binary(bytes))) => return Ok(Some(Message::Binary(bytes))),
                Some(Ok(Frame::Close(_))) => self.end(Ok(()), None),
                Some(Ok(Frame::Ping(_) | Frame::Pong(_) | Frame::Frame(_))) => {}
                Some(Err(Error::Capacity(_))) => self.end(Err(WebSocketError::TooLong), Some(CloseCode::Size)),
                Some(Err(Error::Utf8(_))) => self.end(Err(WebSocketError::Invalid), Some(CloseCode::Invalid)),
                Some(Err(Error::Protocol(it))) if it != ProtocolError::ResetWithoutClosingHandshake => {
                    self.end(Err(WebSocketError::Invalid), Some(CloseCode::Protocol));
                }
                Some(Err(_)) | None => self.end(Err(WebSocketError::Gone), None),
            }
        }
        self.over.unwrap_or(Ok(())).map(|()| None)
    }

    /// Says goodbye, and waits for that of the client: Firefox tells its page of an end that was not
    /// clean if the server hangs up before. Then it waits for the client to hang up: to close with
    /// bytes of it unread would reset the connection, and it could lose the last message.
    async fn finish(mut self, usual: CloseCode) {
        if self.over == Some(Err(WebSocketError::Gone)) {
            return;
        }
        let end = async {
            if let Some((code, reason)) = self.goodbye.take().or(self.over.is_none().then(|| (usual, String::new()))) {
                self.stream.send(Frame::Close(Some(CloseFrame { code, reason: reason.into() }))).await?;
            }
            // Or the answer to the goodbye of the client.
            self.stream.flush().await
        };
        // An error is a client that has left.
        let _ = timeout(self.write_timeout, end).await;
        let mut left = DRAIN;
        let answer = async {
            // Nothing comes after the goodbye of the client, or after an error.
            while left > 0
                && let Some(Ok(frame)) = self.stream.next().await
            {
                left = left.saturating_sub(frame.len() + 1);
            }
        };
        let _ = timeout(GOODBYE, answer).await;
        let io = self.stream.get_mut();
        let drain = async {
            io.shutdown().await?;
            let mut buffer = [0; 1024];
            while left > 0 {
                match io.read(&mut buffer).await? {
                    0 => break,
                    count => left = left.saturating_sub(count),
                }
            }
            Ok::<_, std::io::Error>(())
        };
        let _ = timeout(GOODBYE, drain).await;
    }
}

impl WebSocket {
    pub(crate) async fn run<F>(io: Upgraded, limits: Limits, talk: impl FnOnce(WebSocket) -> F)
    where
        F: Future<Output = Result<(), BoxError>>,
    {
        let (stopping, write_timeout) = (Box::pin(io.stopping()), io.write_timeout());
        let config = WebSocketConfig::default()
            .read_buffer_size(ROOM)
            .write_buffer_size(0)
            .max_message_size(Some(limits.message))
            // A ping has up to 125 bytes, whatever the limit of a message.
            .max_frame_size(Some(limits.message.max(125)));
        let inner = Box::new(Inner {
            stream: WebSocketStream::from_raw_socket(io, Role::Server, Some(config)).await,
            stopping,
            write_timeout,
            idle: limits.idle,
            until: limits.until,
            heard: Instant::now(),
            asked: false,
            over: None,
            goodbye: None,
        });
        let (back, returned) = oneshot::channel();
        let result = talk(WebSocket { inner: Some(inner), back: Some(back) }).await;
        let code = if result.is_ok() { CloseCode::Normal } else { CloseCode::Error };
        match result {
            Err(error) if error.is::<WebSocketError>() => tracing::info!(cause = %error, "a WebSocket ended"),
            Err(error) => tracing::error!(cause = %error, "a WebSocket failed"),
            Ok(()) => {}
        }
        // Later, if another task has it now.
        if let Ok(inner) = returned.await {
            inner.finish(code).await;
        }
    }

    fn inner(&mut self) -> &mut Inner {
        self.inner.as_mut().expect("it is there until the end")
    }

    /// The next message of the client. `None` once it has said goodbye, or the server is
    /// stopping. Then, and after an error, all is over.
    ///
    /// It can be dropped without losing a message, as `tokio::select!` does.
    pub async fn receive(&mut self) -> Result<Option<Message>, WebSocketError> {
        self.inner().receive().await
    }

    /// Sends a message, and waits until the connection has taken it, for
    /// `WRITE_TIMEOUT_SECONDS` at most. That does not say that the client has it.
    pub async fn send(&mut self, message: impl Into<Message>) -> Result<(), WebSocketError> {
        let frame = match message.into() {
            Message::Text(text) => Frame::Text(text.into()),
            Message::Binary(bytes) => Frame::Binary(bytes),
        };
        self.inner().write(frame).await
    }

    /// What to say at the end instead of 1000, or of 1011 after an error: a code from 4000
    /// to 4999, which means what you and the client agree on, and a reason, of which the
    /// first 123 bytes are sent. Nothing can be received or sent any more.
    ///
    /// # Panics
    ///
    /// If it is another code.
    pub fn close(&mut self, code: u16, reason: &str) {
        assert!((4000..5000).contains(&code), "{code} is not a code of an application");
        let inner = self.inner();
        if inner.over.is_none() {
            let reason = &reason[..reason.floor_char_boundary(123)];
            inner.over = Some(Ok(()));
            inner.goodbye = Some((CloseCode::from(code), reason.to_string()));
        }
    }
}
