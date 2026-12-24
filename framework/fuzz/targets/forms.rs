#![no_main]
//! A form with files. What is read does not depend on how the bytes were cut, and is in them as it is.

use http_body::Frame;
use ironwire_files::{Upload, Uploads};
use ironwire_fuzz::{cut, runtime};
use ironwire_web::{Body, Bytes, FromRequest, Request};
use libfuzzer_sys::fuzz_target;
use std::cell::LazyCell;
use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};

thread_local!(static RUNTIME: LazyCell<tokio::runtime::Runtime> = const { LazyCell::new(runtime) });

struct Pieces(std::vec::IntoIter<Bytes>);

impl http_body::Body for Pieces {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        Poll::Ready(self.0.next().map(|it| Ok(Frame::data(it))))
    }
}

const MOST: u64 = 12_000;

type Part = (String, Option<String>, Vec<u8>);

/// All parts, and the status if it is refused then.
async fn read(pieces: &[&[u8]]) -> (Vec<Part>, u16) {
    let pieces: Vec<Bytes> = pieces.iter().map(|it| Bytes::copy_from_slice(it)).collect();
    let mut request = Request::new(Body::new(Pieces(pieces.into_iter())));
    request.headers_mut().insert("content-type", "multipart/form-data; boundary=b".parse().unwrap());
    let limits = Uploads::of_any_kind().max_file(3000).max_files(3).max_total(MOST).max_text(1000);
    let Ok(mut form) = Upload::from_request(&mut request, &limits).await else { panic!("it is a form") };
    let mut all = Vec::new();
    loop {
        let part = match form.next().await {
            Ok(Some(it)) => it,
            Ok(None) => return (all, 200),
            Err(error) => return (all, error.status().as_u16()),
        };
        let (name, client_name) = (part.name().to_string(), part.client_name());
        if name == "skip" {
            continue;
        }
        match part.bytes().await {
            Ok(data) => all.push((name, client_name, data.to_vec())),
            Err(error) => return (all, error.status().as_u16()),
        }
    }
}

fuzz_target!(|input: (Vec<u8>, &[u8])| {
    let (mut cuts, bytes) = input;
    cuts.truncate(64);
    RUNTIME.with(|runtime| {
        runtime.block_on(async {
            let whole = read(&[bytes]).await;
            let parts = read(&cut(bytes, &cuts)).await;
            // What is too long and also wrong can be either.
            let is_same = if bytes.len() as u64 <= MOST {
                whole.0 == parts.0 && (whole.1 == parts.1 || (whole.1 >= 400 && parts.1 >= 400))
            } else {
                // Refused at once if it comes at once. In pieces, there are parts before that, or it has ended.
                whole == (Vec::new(), 413) && matches!(parts.1, 200 | 400..)
            };
            assert!(is_same, "{whole:?}\nand in pieces\n{parts:?}");
            for (_, client_name, data) in whole.0.iter().chain(&parts.0) {
                assert!(data.len() <= 3000 && !data.windows(5).any(|it| it == b"\r\n--b"));
                assert!(data.is_empty() || bytes.windows(data.len()).any(|it| it == data));
                let is_shown = |it: &String| !it.is_empty() && !it.contains(['/', '\\', '\r', '\n', '\0']);
                assert!(client_name.as_ref().is_none_or(is_shown), "{client_name:?}");
            }
        });
    });
});
