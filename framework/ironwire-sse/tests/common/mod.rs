//! A client that reads a stream as a browser does.

// Not each test needs all of it.
#![allow(dead_code)]

use ironwire_test::TestClient;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::time::timeout;

pub const PATIENCE: Duration = Duration::from_secs(20);

/// An `EventSource`, as the HTML standard describes it in section 9.2.6.
pub struct Page {
    io: DuplexStream,
    input: Vec<u8>,
    lines: Vec<u8>,
    pub head: String,
    /// What it says when it comes back.
    pub last: String,
    pub retry: Option<u64>,
}

impl Page {
    pub async fn open(client: &TestClient, path: &str, last: &str) -> Page {
        let mut io = client.connect();
        let last_id = if last.is_empty() { String::new() } else { format!("Last-Event-ID: {last}\r\n") };
        let request = format!("GET {path} HTTP/1.1\r\nHost: a\r\n{last_id}\r\n");
        io.write_all(request.as_bytes()).await.unwrap();
        let mut page =
            Page { io, input: Vec::new(), lines: Vec::new(), head: String::new(), last: last.to_string(), retry: None };
        page.head = loop {
            if let Some(end) = page.input.windows(4).position(|it| it == b"\r\n\r\n") {
                break String::from_utf8(page.input.drain(..end + 4).collect()).unwrap();
            }
            assert!(page.read().await, "no whole head: {:?}", String::from_utf8_lossy(&page.input));
        };
        page
    }

    async fn read(&mut self) -> bool {
        timeout(PATIENCE, self.io.read_buf(&mut self.input)).await.expect("nothing comes").unwrap_or(0) > 0
    }

    /// The next chunk. None if there is none, and the error if the answer is cut.
    async fn chunk(&mut self) -> Result<Option<Vec<u8>>, &'static str> {
        loop {
            if let Some(end) = self.input.windows(2).position(|it| it == b"\r\n") {
                let size = usize::from_str_radix(std::str::from_utf8(&self.input[..end]).unwrap(), 16).unwrap();
                if self.input.len() >= end + 2 + size + 2 {
                    let data = self.input[end + 2..][..size].to_vec();
                    self.input.drain(..end + 2 + size + 2);
                    return Ok(Some(data).filter(|it| !it.is_empty()));
                }
            }
            if !self.read().await {
                return Err("cut");
            }
        }
    }

    /// The name and the text of the next event. None at the end of the stream, whole or not.
    pub async fn next(&mut self) -> Option<(String, String)> {
        loop {
            while let Some(end) = self.lines.windows(2).position(|it| it == b"\n\n") {
                let block = String::from_utf8(self.lines.drain(..end + 2).collect()).unwrap();
                let (mut name, mut data) = ("message".to_string(), Vec::new());
                for line in block.lines() {
                    let (field, value) = line.split_once(':').unwrap_or((line, ""));
                    let value = value.strip_prefix(' ').unwrap_or(value).to_string();
                    match field {
                        "event" => name = value,
                        "data" => data.push(value),
                        "id" => self.last = value,
                        "retry" => self.retry = value.parse().ok(),
                        _ => {}
                    }
                }
                let data = data.join("\n");
                if !data.is_empty() {
                    return Some((name, data));
                }
            }
            match self.chunk().await {
                Ok(Some(it)) => self.lines.extend(it),
                _ => return None,
            }
        }
    }

    /// The text of the next event, which must be of the name `news`.
    pub async fn news(&mut self) -> String {
        let (name, text) = self.next().await.expect("the stream has ended");
        assert_eq!(name, "news", "{text}");
        text
    }

    pub async fn missed(&mut self) {
        assert_eq!(self.next().await, Some(("missed".to_string(), "{}".to_string())));
    }

    /// Reads the lines between the events until they say that the client is somewhere else.
    pub async fn goes_past(&mut self, last: &str) {
        self.is_there().await;
        while self.last == last {
            self.last.clear();
            self.is_there().await;
        }
    }

    /// Reads up to the first line that says where the client is.
    pub async fn is_there(&mut self) {
        while self.last.is_empty() {
            let bytes = self.chunk().await.unwrap().unwrap();
            let text = String::from_utf8(bytes).unwrap();
            self.last = text.split_once("id: ").unwrap().1.split_once('\n').unwrap().0.to_string();
        }
    }
}
