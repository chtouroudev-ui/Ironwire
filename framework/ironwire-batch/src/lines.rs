//! A file, some lines at a time.

use ironwire_web::AppError;
use std::io::{ErrorKind, SeekFrom};
use std::path::PathBuf;
use tokio::fs::File;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, BufReader};

/// A text file that is read from any place, for a `Step` whose place is a number of bytes.
/// The file must not change until the batch is done.
#[derive(Clone, Debug)]
pub struct Lines {
    path: PathBuf,
    longest: u64,
}

/// One line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// Where it begins, in bytes from the start of the file.
    pub start: u64,
    /// Without the end of the line.
    pub bytes: Vec<u8>,
}

impl Line {
    /// An error if it is not UTF-8.
    pub fn text(&self) -> Result<&str, AppError> {
        std::str::from_utf8(&self.bytes).map_err(|_| AppError::internal("the line is not UTF-8"))
    }
}

impl Lines {
    pub fn new(path: impl Into<PathBuf>) -> Lines {
        Lines { path: path.into(), longest: 1 << 20 }
    }

    /// How long a line can be, in bytes. A longer one is an error. 1 MiB.
    pub fn longest(mut self, bytes: u64) -> Lines {
        self.longest = bytes;
        self
    }

    /// Up to `count` lines from `start` on, and where the next one begins; none at the end
    /// of the file. The last line needs no end.
    pub async fn read(&self, start: u64, count: usize) -> Result<(Vec<Line>, Option<u64>), AppError> {
        let failed = |it: std::io::Error| match it.kind() {
            ErrorKind::NotFound => AppError::internal("the file is not there"),
            _ => AppError::internal(format!("cannot read the file: {it}")),
        };
        let mut file = File::open(&self.path).await.map_err(failed)?;
        let length = file.metadata().await.map_err(failed)?.len();
        if start > length {
            return Err(AppError::internal("the file is shorter than it was"));
        }
        file.seek(SeekFrom::Start(start)).await.map_err(failed)?;
        let mut file = BufReader::new(file);
        let (mut lines, mut place) = (Vec::new(), start);
        while lines.len() < count {
            let mut bytes = Vec::new();
            let mut one = (&mut file).take(self.longest + 2);
            let read = one.read_until(b'\n', &mut bytes).await.map_err(failed)? as u64;
            if read == 0 {
                return Ok((lines, None));
            }
            if bytes.pop_if(|it| *it == b'\n').is_some() {
                bytes.pop_if(|it| *it == b'\r');
            }
            if bytes.len() as u64 > self.longest {
                return Err(AppError::internal(format!("the line at byte {place} is too long")));
            }
            lines.push(Line { start: place, bytes });
            place += read;
        }
        Ok((lines, (place < length).then_some(place)))
    }
}
