//! A service that answers what it is told to, right or wrong, and keeps what it
//! was sent.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone)]
pub enum Say {
    /// These bytes, on a connection that stays open.
    Bytes(String),
    /// These bytes after a while.
    Late(Duration, String),
    /// These bytes, then the end of the connection.
    Cut(String),
    /// Nothing, for ever.
    Nothing,
}

/// An answer with this status, more headers (each with its line end) and body.
pub fn say(status: u16, headers: &str, body: &str) -> Say {
    Say::Bytes(text(status, headers, body))
}

pub fn text(status: u16, headers: &str, body: &str) -> String {
    format!("HTTP/1.1 {status} Whatever\r\nContent-Length: {}\r\n{headers}\r\n{body}", body.len())
}

#[derive(Default)]
struct State {
    script: VecDeque<Say>,
    then: Option<Say>,
    requests: Vec<String>,
}

#[derive(Clone)]
pub struct Fake {
    pub url: String,
    state: Arc<Mutex<State>>,
}

impl Fake {
    /// Answers with each of these once, then always with a 200.
    pub async fn start(script: impl IntoIterator<Item = Say>) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = State { script: script.into_iter().collect(), ..State::default() };
        let fake = Fake { url, state: Arc::new(Mutex::new(state)) };
        let serving = fake.clone();
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                tokio::spawn(serving.clone().serve(stream));
            }
        });
        fake
    }

    /// What to answer once the script is over.
    pub fn then(&self, say: Say) {
        self.state.lock().unwrap().then = Some(say);
    }

    /// The heads and bodies of the requests that came.
    pub fn requests(&self) -> Vec<String> {
        self.state.lock().unwrap().requests.clone()
    }

    pub fn count(&self) -> usize {
        self.state.lock().unwrap().requests.len()
    }

    async fn serve(self, mut stream: TcpStream) {
        let mut bytes = Vec::new();
        loop {
            let length = loop {
                if let Some(length) = request_length(&bytes) {
                    break length;
                }
                if !matches!(stream.read_buf(&mut bytes).await, Ok(count) if count > 0) {
                    return;
                }
            };
            let request: Vec<u8> = bytes.drain(..length).collect();
            let say = {
                let mut state = self.state.lock().unwrap();
                state.requests.push(String::from_utf8(request).unwrap());
                let next = state.script.pop_front().or_else(|| state.then.clone());
                next.unwrap_or_else(|| say(200, "", "\"fine\""))
            };
            match say {
                Say::Bytes(text) => stream.write_all(text.as_bytes()).await.unwrap(),
                Say::Late(time, text) => {
                    tokio::time::sleep(time).await;
                    let _ = stream.write_all(text.as_bytes()).await;
                }
                Say::Cut(text) => {
                    let _ = stream.write_all(text.as_bytes()).await;
                    return;
                }
                Say::Nothing => std::future::pending().await,
            }
        }
    }
}

/// How long the first request is, once it is all there.
fn request_length(bytes: &[u8]) -> Option<usize> {
    let head = bytes.windows(4).position(|it| it == b"\r\n\r\n")? + 4;
    let text = String::from_utf8_lossy(&bytes[..head]).to_lowercase();
    let body = text.lines().find_map(|it| it.strip_prefix("content-length: ")).map_or(0, |it| it.parse().unwrap());
    (bytes.len() >= head + body).then_some(head + body)
}
