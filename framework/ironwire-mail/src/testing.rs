//! A mail server for tests, which delivers nothing.

use crate::{MailConfig, Tls};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

/// A mail that a `TestMailbox` got.
#[derive(Clone, Debug)]
pub struct Received {
    pub from: String,
    /// All who get it, also those whom nobody sees.
    pub to: Vec<String>,
    /// The headers and the text, as they were sent.
    pub message: String,
}

impl Received {
    /// The value of a header, or nothing.
    pub fn header(&self, name: &str) -> &str {
        let head = self.message.split("\r\n\r\n").next().unwrap_or_default();
        let mut lines = head.split("\r\n").filter_map(|it| it.split_once(": "));
        lines.find(|it| it.0.eq_ignore_ascii_case(name)).map_or("", |it| it.1)
    }
}

/// A server on this machine that keeps what it gets.
///
/// ```no_run
/// # use ironwire_mail::{Mail, Mailer, testing::TestMailbox};
/// # async fn example() {
/// let mailbox = TestMailbox::start().await;
/// let mailer = Mailer::new(&mailbox.config()).unwrap();
/// // ... and what the application does with it. Then:
/// assert_eq!(mailbox.received()[0].header("Subject"), "Your order");
/// # }
/// ```
pub struct TestMailbox {
    address: SocketAddr,
    received: Arc<Mutex<Vec<Received>>>,
    server: JoinHandle<()>,
}

impl TestMailbox {
    /// # Panics
    ///
    /// If there is no port left.
    pub async fn start() -> TestMailbox {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("no port");
        let address = listener.local_addr().expect("no address");
        let received = Arc::<Mutex<Vec<Received>>>::default();
        let all = received.clone();
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let all = all.clone();
                tokio::spawn(async move {
                    // An error is a client that has left.
                    let _ = serve(stream, &all).await;
                });
            }
        });
        TestMailbox { address, received, server }
    }

    /// The settings for a `Mailer` that sends to it, from `test@example.org`.
    pub fn config(&self) -> MailConfig {
        let config = MailConfig::new(self.address.ip().to_string(), "Test <test@example.org>");
        MailConfig { port: Some(self.address.port()), tls: Tls::None, ..config }
    }

    /// All mails so far, the first one first.
    pub fn received(&self) -> Vec<Received> {
        self.received.lock().unwrap_or_else(|it| it.into_inner()).clone()
    }
}

impl Drop for TestMailbox {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn serve(stream: TcpStream, all: &Mutex<Vec<Received>>) -> std::io::Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let (mut from, mut to) = (String::new(), Vec::new());
    writer.write_all(b"220 test\r\n").await?;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let address = |line: &str| line.split_once('<').and_then(|it| Some(it.1.split_once('>')?.0.to_string()));
        let command = line.get(..4).unwrap_or_default().to_ascii_uppercase();
        let answer: &[u8] = match command.as_str() {
            "EHLO" => b"250-test\r\n250 8BITMIME\r\n",
            "MAIL" => {
                from = address(&line).unwrap_or_default();
                to.clear();
                b"250 ok\r\n"
            }
            "RCPT" => {
                to.extend(address(&line));
                b"250 ok\r\n"
            }
            "DATA" => {
                writer.write_all(b"354 go on\r\n").await?;
                let mut message = Vec::new();
                while !message.ends_with(b"\r\n.\r\n") {
                    message.push(reader.read_u8().await?);
                }
                message.truncate(message.len() - 3);
                let message = String::from_utf8_lossy(&message).replace("\r\n..", "\r\n.");
                let one = Received { from: std::mem::take(&mut from), to: std::mem::take(&mut to), message };
                all.lock().unwrap_or_else(|it| it.into_inner()).push(one);
                b"250 ok\r\n"
            }
            "QUIT" => return writer.write_all(b"221 bye\r\n").await,
            "NOOP" | "RSET" => b"250 ok\r\n",
            _ => b"502 not here\r\n",
        };
        writer.write_all(answer).await?;
    }
}
