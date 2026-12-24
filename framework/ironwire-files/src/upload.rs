//! What a handler sees of a form with files.

use crate::form::{Form, Head};
use ironwire_web::measure::{self, FILES_REFUSED};
use ironwire_web::{AppError, Bytes, FromRef, FromRequest, Request, Room, StatusCode};

/// How much of a file is looked at to know what it is.
const START: usize = 8 << 10;

/// What a form with files may have. Part of the state of an application that takes an [`Upload`].
#[derive(Clone, Debug)]
pub struct Uploads {
    /// None if anything is taken.
    kinds: Option<Vec<&'static str>>,
    pub(crate) max_file: u64,
    pub(crate) max_files: usize,
    pub(crate) max_total: u64,
    pub(crate) max_text: usize,
    pub(crate) max_parts: usize,
    pub(crate) min_rate: u32,
}

impl Uploads {
    /// Takes files of these kinds only, such as `image/png`. What a file is, its first bytes say, and not the
    /// client.
    ///
    /// # Panics
    ///
    /// If the first bytes cannot say that a file is of this kind, as for `text/csv`.
    pub fn of(kinds: &[&'static str]) -> Uploads {
        for kind in kinds {
            assert!(infer::is_mime_supported(kind), "nobody can tell from its content that a file is {kind:?}");
        }
        Uploads { kinds: Some(kinds.to_vec()), ..Uploads::of_any_kind() }
    }

    /// Takes any file. Those whose first bytes say nothing are `application/octet-stream`.
    pub fn of_any_kind() -> Uploads {
        Uploads {
            kinds: None,
            max_file: 10 << 20,
            max_files: 10,
            max_total: 50 << 20,
            max_text: 64 << 10,
            max_parts: 100,
            min_rate: 1024,
        }
    }

    /// The most bytes of one file. 10 MiB.
    pub fn max_file(self, bytes: u64) -> Uploads {
        Uploads { max_file: bytes, max_total: self.max_total.max(bytes.saturating_add(1 << 20)), ..self }
    }

    /// The most files of one form. 10.
    pub fn max_files(self, count: usize) -> Uploads {
        Uploads { max_files: count, ..self }
    }

    /// The most bytes of one form, with all its files. 50 MiB, or a little more than one file.
    pub fn max_total(self, bytes: u64) -> Uploads {
        Uploads { max_total: bytes, ..self }
    }

    /// The most bytes of a field that is not a file. 64 KiB.
    pub fn max_text(self, bytes: usize) -> Uploads {
        Uploads { max_text: bytes, ..self }
    }

    /// The least bytes per second that a client has to send, on average, after half a minute of waiting for it.
    /// 1,024.
    pub fn min_rate(self, bytes: u32) -> Uploads {
        Uploads { min_rate: bytes, ..self }
    }
}

/// A form with files, `multipart/form-data`, whose parts a handler reads one after the other while the client
/// sends them.
///
/// Its route has to be [`streamed`](ironwire_web::Methods::streamed). Otherwise the whole form is in memory
/// first, and can have `Config::max_body` bytes only.
pub struct Upload(Form);

impl<S: Sync> FromRequest<S> for Upload
where
    Uploads: FromRef<S>,
{
    type Rejection = AppError;

    const TAKES_BODY: bool = true;

    async fn from_request(request: &mut Request, state: &S) -> Result<Upload, AppError> {
        let room = request.extensions().get::<Room>().cloned();
        let body = std::mem::take(request.body_mut());
        Form::new(request.headers(), body, room, Uploads::from_ref(state)).map(Upload).inspect_err(refused)
    }
}

fn refused(error: &AppError) {
    let reason = match error.status() {
        StatusCode::PAYLOAD_TOO_LARGE => "size",
        StatusCode::UNSUPPORTED_MEDIA_TYPE => "kind",
        StatusCode::REQUEST_TIMEOUT => "slow",
        StatusCode::SERVICE_UNAVAILABLE => "busy",
        _ => "invalid",
    };
    measure::count(&FILES_REFUSED, &[("reason", reason.into())]);
}

impl Upload {
    /// The next part, in the order of the form. What was not read of the one before is left out. None at the end.
    ///
    /// A field for a file that nobody has chosen is left out too.
    pub async fn next(&mut self) -> Result<Option<Part<'_>>, AppError> {
        self.0.kept = 0;
        let head = self.0.next().await.inspect_err(refused)?;
        Ok(head.map(|head| Part { form: &mut self.0, head, start: Bytes::new(), kind: None }))
    }
}

/// One field of a form: a file, or a text.
pub struct Part<'a> {
    form: &'a mut Form,
    head: Head,
    /// What was read to know its kind.
    start: Bytes,
    kind: Option<&'static str>,
}

impl Part<'_> {
    /// The name of the field.
    pub fn name(&self) -> &str {
        &self.head.name
    }

    pub fn is_file(&self) -> bool {
        self.head.file_name.is_some()
    }

    /// The name that the client gives the file, to show it to people: without folders, line breaks and what
    /// turns text around, and with at most 200 characters.
    ///
    /// **Never a path, and never to say what the file is.** [`Files::save`](crate::Files::save) chooses a
    /// name of its own.
    pub fn client_name(&self) -> Option<String> {
        self.head.file_name.as_deref().map(shown)
    }

    /// The kind of the file, by its first bytes: 415 if [`Uploads`] does not have it.
    pub async fn kind(&mut self) -> Result<&'static str, AppError> {
        if let Some(kind) = self.kind {
            return Ok(kind);
        }
        let mut start = Vec::new();
        while start.len() < START
            && let Some(bytes) = self.form.data().await.inspect_err(refused)?
        {
            start.extend_from_slice(&bytes);
        }
        let kind = infer::get(&start).map(|it| it.mime_type());
        self.start = start.into();
        let kind = match (&self.form.limits.kinds, kind) {
            (Some(kinds), Some(kind)) if kinds.contains(&kind) => kind,
            (Some(kinds), _) => {
                let error = AppError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE);
                let error = error.with_detail(format!("The file has to be one of {}.", kinds.join(", ")));
                refused(&error);
                return Err(error);
            }
            (None, kind) => kind.unwrap_or("application/octet-stream"),
        };
        self.kind = Some(kind);
        Ok(kind)
    }

    /// The next bytes. None at the end. If this is a file, its kind is checked first.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, AppError> {
        if self.is_file() {
            self.kind().await?;
        }
        if !self.start.is_empty() {
            return Ok(Some(std::mem::take(&mut self.start)));
        }
        self.form.data().await.inspect_err(refused)
    }

    /// All of it, in memory. For a file, [`Files::save`](crate::Files::save) is better.
    pub async fn bytes(mut self) -> Result<Bytes, AppError> {
        let mut all = Vec::new();
        while let Some(bytes) = self.chunk().await? {
            all.extend_from_slice(&bytes);
            self.keep(all.len())?;
        }
        Ok(all.into())
    }

    /// The text of a field.
    pub async fn text(self) -> Result<String, AppError> {
        let name = self.head.name.clone();
        let bytes = self.bytes().await?;
        String::from_utf8(bytes.into()).map_err(|_| AppError::bad_request(format!("The field {name:?} is not UTF-8.")))
    }

    /// Says how much of it is in memory outside of this.
    pub(crate) fn keep(&mut self, bytes: usize) -> Result<(), AppError> {
        self.form.kept = bytes;
        self.form.hold().inspect_err(refused)
    }
}

/// What people can see of a name that somebody has sent.
fn shown(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    // Two line breaks that are no control characters, and what can turn the text after it (Bidi_Control of Unicode).
    let breaks = |it: char| matches!(it, '\u{2028}' | '\u{2029}');
    let turns = |it: char| {
        matches!(it, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    let name: String = name.chars().filter(|it| !it.is_control() && !breaks(*it) && !turns(*it)).take(200).collect();
    match name.trim() {
        "" | "." | ".." => "file".into(),
        name => name.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_for_people() {
        for (sent, expected) in [
            ("tea.png", "tea.png"),
            ("../../etc/passwd", "passwd"),
            ("C:\\Users\\ada\\tée 1.png", "tée 1.png"),
            ("..", "file"),
            ("a/", "file"),
            ("gnp.\u{202e}exe\r\n\0", "gnp.exe"),
            ("a\u{2028}b\u{2029}c\u{61c}d\u{85}e\u{200e}\u{200f}\u{2066}\u{2069}.png", "abcde.png"),
        ] {
            assert_eq!(shown(sent), expected);
        }
        assert_eq!(shown(&"é".repeat(500)).chars().count(), 200);
    }

    #[test]
    #[should_panic(expected = "text/csv")]
    fn a_kind_that_nobody_can_tell() {
        Uploads::of(&["image/png", "text/csv"]);
    }
}
