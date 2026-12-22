//! A minimal Tokio server for the load test: it parses request heads with the
//! library and answers with the numbers it got. A test program, not a server
//! to use: it does not know bodies, so it would take one for a request.
//!
//! Usage: server ADDRESS

use ironwire_core::{Head, HeadError, parse_head};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// More than the longest head that the parser accepts.
const MOST: usize = 64 << 10;

fn response(status: &str, body: &str) -> Vec<u8> {
    format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
}

fn class(error: HeadError) -> &'static str {
    match error {
        HeadError::BadMethod | HeadError::BadTarget | HeadError::BadVersion | HeadError::LineTooLong => "BadLine",
        HeadError::BadField | HeadError::TooManyFields | HeadError::BlockTooLong => "BadHeaders",
    }
}

async fn serve(mut stream: TcpStream) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    let mut buffer = Vec::new();
    let mut calls = 0u32;
    loop {
        // Answer every whole head in the buffer, then write the answers at once.
        let (mut start, mut answers, mut is_last) = (0, Vec::new(), false);
        loop {
            calls += 1;
            let head = if calls.is_multiple_of(256) {
                // On a thread that Tokio may have just started.
                let copy = buffer[start..].to_vec();
                tokio::task::spawn_blocking(move || parse_head(&copy)).await?
            } else {
                parse_head(&buffer[start..])
            };
            match head {
                Head::Complete(it) => {
                    let body =
                        format!("{} {} {:?} {} {}", it.method_len, it.target_len, it.version, it.field_count, it.end);
                    answers.extend(response("200 OK", &body));
                    start += it.end;
                }
                Head::Partial if buffer.len() - start > MOST => {
                    answers.extend(response("431 Request Header Fields Too Large", "too long"));
                    is_last = true;
                    break;
                }
                Head::Partial => break,
                Head::Invalid(error) => {
                    answers.extend(response("400 Bad Request", class(error)));
                    is_last = true;
                    break;
                }
            }
        }
        buffer.drain(..start);
        stream.write_all(&answers).await?;
        if is_last {
            break;
        }
        if stream.read_buf(&mut buffer).await? == 0 {
            return Ok(());
        }
    }
    // Closing with unread bytes would reset the connection, and the client
    // could miss the answer. Read what is left, up to a limit.
    stream.shutdown().await?;
    let mut rest = [0; 4096];
    let mut left = 1 << 20;
    while left > 0 {
        match stream.read(&mut rest).await? {
            0 => break,
            count => left -= count.min(left),
        }
    }
    Ok(())
}

fn main() -> std::io::Result<()> {
    let address = std::env::args().nth(1).expect("an address");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        // Blocking threads end after a short idle time, so new ones start all along.
        .thread_keep_alive(Duration::from_millis(1))
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let listener = TcpListener::bind(address).await?;
        loop {
            let (stream, _) = listener.accept().await?;
            tokio::spawn(serve(stream));
        }
    })
}
