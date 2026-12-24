//! A body of `multipart/form-data` (RFC 7578), read as it arrives.
//!
//! What is in memory is at most one frame of the body, and the few bytes that may be the start of a boundary.

use crate::upload::Uploads;
use ironwire_core::{Field, parse_field};
use ironwire_web::{AppError, Body, BoxError, Bytes, HeaderMap, Room, StatusCode, header};
use memchr::memmem::Finder;
use std::future::poll_fn;
use std::pin::Pin;
use std::time::Duration;
use tokio::time::{Instant, timeout};

/// The most bytes before the first boundary and after the last.
const MOST_AROUND: usize = 4 << 10;
/// The most bytes of a line of the head of a part, and the most lines.
const MOST_HEAD: usize = 8 << 10;
const MOST_FIELDS: usize = 20;
/// How long a client can take without having to keep to the rate.
const GRACE: Duration = Duration::from_secs(30);

pub(crate) struct Form {
    body: Body,
    pub limits: Uploads,
    /// A line break, two hyphens and the boundary.
    delimiter: Finder<'static>,
    buffer: Vec<u8>,
    /// How much of the buffer was used.
    at: usize,
    total: u64,
    /// How long this has waited for the client.
    waited: Duration,
    place: Place,
    parts: usize,
    files: usize,
    room: Option<Room>,
    /// How much whoever has the data of a part keeps of it.
    pub kept: usize,
}

#[derive(PartialEq)]
enum Place {
    Start,
    /// In the data of a part, which can have so many bytes more.
    Data(u64),
    /// After a boundary.
    Between,
    End,
}

/// What the head of a part says.
pub(crate) struct Head {
    pub name: String,
    /// As it was sent. None if this is not a file.
    pub file_name: Option<String>,
}

fn invalid(detail: &'static str) -> AppError {
    AppError::bad_request(detail)
}

fn too_large(detail: String) -> AppError {
    AppError::new(StatusCode::PAYLOAD_TOO_LARGE).with_detail(detail)
}

impl Form {
    pub fn new(headers: &HeaderMap, body: Body, room: Option<Room>, limits: Uploads) -> Result<Form, AppError> {
        let kind = headers.get(header::CONTENT_TYPE).map_or(&b""[..], |it| it.as_bytes());
        let boundary = boundary(kind).ok_or_else(|| {
            let error = AppError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE);
            error.with_detail("This takes a form with files: multipart/form-data, with a boundary.")
        })?;
        let delimiter = Finder::new(&[b"\r\n--", &*boundary].concat()).into_owned();
        // So the first boundary looks like all others.
        let buffer = b"\r\n".to_vec();
        let (waited, place) = (Duration::ZERO, Place::Start);
        Ok(Form { body, limits, delimiter, buffer, at: 0, total: 0, waited, place, parts: 0, files: 0, room, kept: 0 })
    }

    fn rest(&self) -> &[u8] {
        &self.buffer[self.at..]
    }

    /// Waits for more of the body. False if this was all.
    async fn more(&mut self) -> Result<bool, AppError> {
        self.buffer.drain(..self.at);
        self.at = 0;
        let start = Instant::now();
        let next = poll_fn(|cx| http_body::Body::poll_frame(Pin::new(&mut self.body), cx));
        let next = timeout(GRACE, next).await;
        self.waited += start.elapsed();
        let slow = || AppError::new(StatusCode::REQUEST_TIMEOUT).with_detail("The files came too slowly.");
        let frame = match next.map_err(|_| slow())? {
            Some(Ok(frame)) => frame,
            Some(Err(error)) => return Err(broken(error)),
            None => return Ok(false),
        };
        // Trailers have nothing that matters here.
        let Ok(data) = frame.into_data() else { return Ok(true) };
        self.total += data.len() as u64;
        if self.total > self.limits.max_total {
            return Err(too_large(format!("All together is longer than {} bytes.", self.limits.max_total)));
        }
        if self.waited > GRACE && (self.total as f64) < self.waited.as_secs_f64() * self.limits.min_rate as f64 {
            return Err(slow());
        }
        self.buffer.extend_from_slice(&data);
        self.hold()?;
        Ok(true)
    }

    /// Says how much is in memory now.
    pub fn hold(&self) -> Result<(), AppError> {
        match &self.room {
            Some(room) if !room.hold(self.buffer.len() + self.kept) => {
                Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause("MAX_BODIES_BYTES is reached"))
            }
            _ => Ok(()),
        }
    }

    async fn need_more(&mut self) -> Result<(), AppError> {
        match self.more().await? {
            true => Ok(()),
            false => Err(invalid("The form ends in the middle.")),
        }
    }

    /// The next bytes of the part. None at its end.
    pub async fn data(&mut self) -> Result<Option<Bytes>, AppError> {
        let Place::Data(left) = self.place else { return Ok(None) };
        let length = self.delimiter.needle().len();
        let count = loop {
            match self.delimiter.find(self.rest()) {
                Some(0) => {
                    self.at += length;
                    self.place = Place::Between;
                    return Ok(None);
                }
                Some(at) => break at,
                // The last bytes may be the start of a boundary.
                None if self.rest().len() >= length => break self.rest().len() + 1 - length,
                None => self.need_more().await?,
            }
        };
        let Some(left) = left.checked_sub(count as u64) else {
            return Err(too_large("One of its parts is too long.".into()));
        };
        self.place = Place::Data(left);
        let bytes = Bytes::copy_from_slice(&self.rest()[..count]);
        self.at += count;
        Ok(Some(bytes))
    }

    /// The next part, after what is left of this one. None at the end of the form.
    pub async fn next(&mut self) -> Result<Option<Head>, AppError> {
        loop {
            match self.place {
                Place::End => return Ok(None),
                Place::Start => {
                    // Nobody sends more than an empty line before the first boundary.
                    self.place = Place::Data(MOST_AROUND as u64);
                    continue;
                }
                Place::Data(_) => {
                    while self.data().await?.is_some() {}
                }
                Place::Between => {}
            }
            while self.rest().len() < 2 {
                self.need_more().await?;
            }
            if self.rest().starts_with(b"--") {
                self.place = Place::End;
                // The connection can go on if nothing is left of the body.
                let before = self.total;
                while self.total - before <= MOST_AROUND as u64 && self.more().await.unwrap_or(false) {
                    self.at = self.buffer.len();
                }
                return Ok(None);
            }
            if !self.rest().starts_with(b"\r\n") {
                return Err(invalid("After a boundary there is something else than a line break."));
            }
            self.at += 2;
            let head = self.head().await?;
            self.parts += 1;
            if self.parts > self.limits.max_parts {
                return Err(too_large(format!("There are more than {} parts.", self.limits.max_parts)));
            }
            let Some(file_name) = &head.file_name else {
                self.place = Place::Data(self.limits.max_text as u64);
                return Ok(Some(head));
            };
            if file_name.is_empty() {
                // A browser sends this if nobody has chosen a file.
                self.place = Place::Data(0);
                continue;
            }
            self.files += 1;
            if self.files > self.limits.max_files {
                return Err(too_large(format!("There are more than {} files.", self.limits.max_files)));
            }
            self.place = Place::Data(self.limits.max_file);
            return Ok(Some(head));
        }
    }

    async fn head(&mut self) -> Result<Head, AppError> {
        let mut disposition = None;
        for _ in 0..=MOST_FIELDS {
            // A client can send single bytes: a line is read once its end can be there, and not for each of them.
            let mut seen = 0;
            let (field, length) = loop {
                let rest = self.rest();
                if rest.starts_with(b"\r\n") {
                    self.at += 2;
                    let head = disposition.and_then(|it: Vec<u8>| head_of(&it));
                    return head.ok_or_else(|| invalid("A part of the form has no name."));
                }
                let has_end = memchr::memchr(b'\n', &rest[seen..]).is_some();
                seen = rest.len();
                if has_end || seen > MOST_HEAD {
                    match parse_field(rest) {
                        Field::Complete(field, length) if length <= MOST_HEAD => break (field, length),
                        Field::Partial if rest.len() <= MOST_HEAD => {}
                        _ => return Err(invalid("The head of a part is not valid.")),
                    }
                }
                self.need_more().await?;
            };
            let rest = self.rest();
            if field.name(rest).eq_ignore_ascii_case(b"content-disposition") {
                if disposition.is_some() {
                    return Err(invalid("A part of the form has two names."));
                }
                disposition = Some(field.value(rest).to_vec());
            }
            self.at += length;
        }
        Err(invalid("The head of a part has too many lines."))
    }
}

fn broken(error: BoxError) -> AppError {
    // Its own, such as those of HTTP/2, say what the client did.
    ironwire_web::broken(error, "The body broke off.")
}

/// That of a `Content-Type`, if it is of a form.
fn boundary(kind: &[u8]) -> Option<Vec<u8>> {
    let (kind, parameters) = kind.split_at(kind.iter().position(|it| *it == b';')?);
    if !kind.trim_ascii().eq_ignore_ascii_case(b"multipart/form-data") {
        return None;
    }
    let mut found = None;
    for (name, value) in Parameters(parameters) {
        if name.eq_ignore_ascii_case(b"boundary") && found.replace(value).is_some() {
            return None;
        }
    }
    // RFC 2046, section 5.1.1.
    let is_allowed = |it: &u8| it.is_ascii_alphanumeric() || b"'()+_,-./:=? ".contains(it);
    found.filter(|it| (1..=70).contains(&it.len()) && it.iter().all(is_allowed) && !it.ends_with(b" "))
}

/// None if there is no name, or if it is said twice.
fn head_of(disposition: &[u8]) -> Option<Head> {
    let (kind, parameters) = disposition.split_at(disposition.iter().position(|it| *it == b';')?);
    if !kind.trim_ascii().eq_ignore_ascii_case(b"form-data") {
        return None;
    }
    let (mut name, mut file_name) = (None, None);
    for (key, value) in Parameters(parameters) {
        // `filename*` is not for forms (RFC 7578, section 4.2).
        let place = match () {
            () if key.eq_ignore_ascii_case(b"name") => &mut name,
            () if key.eq_ignore_ascii_case(b"filename") => &mut file_name,
            () => continue,
        };
        // What browsers write for these three.
        let text = String::from_utf8_lossy(&value).replace("%22", "\"").replace("%0D", "\r").replace("%0A", "\n");
        if place.replace(text).is_some() {
            return None;
        }
    }
    Some(Head { name: name?, file_name })
}

/// `; name=value; name="value"`, until the end or something else.
struct Parameters<'a>(&'a [u8]);

impl<'a> Iterator for Parameters<'a> {
    type Item = (&'a [u8], Vec<u8>);

    fn next(&mut self) -> Option<Self::Item> {
        let text = self.0.trim_ascii_start().strip_prefix(b";")?;
        let (name, text) = text.split_at(text.iter().position(|it| *it == b'=')?);
        let text = &text[1..];
        let mut value = Vec::new();
        let Some(quoted) = text.strip_prefix(b"\"") else {
            let end = text.iter().position(|it| *it == b';').unwrap_or(text.len());
            self.0 = &text[end..];
            return Some((name.trim_ascii(), text[..end].trim_ascii().to_vec()));
        };
        let mut rest = quoted;
        loop {
            match rest {
                [b'"', after @ ..] => {
                    self.0 = after;
                    return Some((name.trim_ascii(), value));
                }
                // Before anything else, a backslash is one of a path of Windows.
                [b'\\', b'"', after @ ..] => {
                    value.push(b'"');
                    rest = after;
                }
                [byte, after @ ..] => {
                    value.push(*byte);
                    rest = after;
                }
                [] => {
                    self.0 = &[];
                    return None;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boundaries() {
        let of = |kind: &str| boundary(kind.as_bytes()).map(|it| String::from_utf8(it).unwrap());
        assert_eq!(of("multipart/form-data; boundary=ab-c").as_deref(), Some("ab-c"));
        assert_eq!(of("Multipart/Form-Data ; charset=utf-8;BOUNDARY=\"a b\"").as_deref(), Some("a b"));
        let long = format!("multipart/form-data; boundary={}", "x".repeat(71));
        for bad in [
            "multipart/form-data",
            "multipart/form-data; boundary=",
            "multipart/form-data; boundary=a; boundary=b",
            "multipart/form-data; boundary=\"a\r\nb\"",
            "multipart/form-data; boundary=\"a",
            "multipart/mixed; boundary=a",
            "text/plain; x=multipart/form-data; boundary=a",
            &long,
        ] {
            assert_eq!(of(bad), None, "{bad}");
        }
    }

    #[tokio::test]
    async fn no_room_is_no_client_that_is_gone() {
        use http_body::Frame;
        use std::task::{Context, Poll};
        struct Ends(Option<BoxError>);
        impl http_body::Body for Ends {
            type Data = Bytes;
            type Error = BoxError;

            fn poll_frame(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
                Poll::Ready(self.0.take().map(Err))
            }
        }
        let headers = HeaderMap::from_iter([(header::CONTENT_TYPE, "multipart/form-data; boundary=x".parse().unwrap())]);
        for (error, status) in [(ironwire_web::NoRoom.into(), 503), ("the client is gone".into(), 400)] {
            let mut form = Form::new(&headers, Body::new(Ends(Some(error))), None, Uploads::of_any_kind()).unwrap();
            assert_eq!(form.more().await.unwrap_err().status(), status);
        }
    }

    #[test]
    fn heads() {
        let of = |text: &str| head_of(text.as_bytes()).map(|it| (it.name, it.file_name));
        let some = |name: &str, file: Option<&str>| Some((name.to_string(), file.map(str::to_string)));
        assert_eq!(of("form-data; name=\"a;b\""), some("a;b", None));
        assert_eq!(of("form-data; name=a; filename=\"C:\\x\\é\\\"%22.png\""), some("a", Some("C:\\x\\é\"\".png")));
        assert_eq!(of("form-data; filename=\"\"; name=\"a%0D%0Ab\""), some("a\r\nb", Some("")));
        assert_eq!(of("form-data; name=\"a\"; filename*=UTF-8''x"), some("a", None));
        for bad in ["form-data", "form-data; filename=\"a\"", "form-data; name=a; name=b", "attachment; name=a", "form-data; name=\"a"] {
            assert_eq!(of(bad), None, "{bad}");
        }
    }
}
