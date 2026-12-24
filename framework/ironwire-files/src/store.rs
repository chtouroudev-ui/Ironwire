//! Where files are kept: a disk, or a store that speaks S3.

use crate::config::{DiskConfig, FilesConfig, S3Config};
use crate::link;
use crate::upload::Part;
use futures_util::stream::BoxStream;
use futures_util::{Stream, StreamExt, TryStreamExt};
use http_body::Frame;
use ironwire_web::measure::{self, FILES_BYTES};
use ironwire_web::{AppError, Body, BoxError, Bytes, HeaderValue, Method, Response, StatusCode, header};
use object_store::aws::{AmazonS3, AmazonS3Builder};
use object_store::buffered::BufWriter;
use object_store::list::{PaginatedListOptions, PaginatedListStore};
use object_store::local::LocalFileSystem;
use object_store::path::Path;
use object_store::signer::{SignedUrlOptions, Signer};
use object_store::{Attribute, Attributes, ClientOptions, ObjectMeta, ObjectStore, ObjectStoreExt, RetryConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

/// How much of a file is sent to S3 at once, the least that it takes, and written to a disk at once.
const S3_PART: usize = 5 << 20;
const DISK_PART: usize = 256 << 10;
/// How many of them are on their way.
const AT_ONCE: usize = 2;
/// How many files a sweep looks at at once.
const SWEEP: usize = 500;
/// How many S3 lists at once, its most.
const PAGE: usize = 1000;

/// A place for files, or a folder in it. Clones are the same place.
#[derive(Clone)]
pub struct Files {
    pub(crate) place: Arc<Place>,
    store: Arc<dyn ObjectStore>,
    /// Nothing, or a name and a slash.
    folder: String,
}

pub(crate) enum Place {
    Disk(DiskConfig),
    S3(AmazonS3),
}

/// A file that was saved. The application keeps this, such as in a table: the store has only the bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    /// Its name in the store, which nobody can guess.
    pub key: String,
    /// What the client called it, to show it: [`Part::client_name`].
    pub name: String,
    /// What its first bytes say that it is, such as `image/png`.
    pub kind: String,
    pub size: u64,
    /// The SHA-256 of its bytes, in hexadecimal: the same for the same file.
    pub sha256: String,
}

impl Files {
    /// Makes the folder of a disk. Whether a store on the network is there, [`check`](Files::check) says.
    pub fn new(config: FilesConfig) -> io::Result<Files> {
        let (place, store): (Place, Arc<dyn ObjectStore>) = match config {
            FilesConfig::Disk(config) => {
                std::fs::create_dir_all(&config.dir)?;
                let disk = LocalFileSystem::new_with_prefix(&config.dir).map_err(io::Error::other)?;
                (Place::Disk(config), Arc::new(disk.with_fsync(true)))
            }
            FilesConfig::S3(config) => {
                let store = s3(config).map_err(io::Error::other)?;
                (Place::S3(store.clone()), Arc::new(store))
            }
        };
        Ok(Files { place: Arc::new(place), store, folder: String::new() })
    }

    /// A folder in this one, such as one for each customer. It has only its own files: those of another folder are
    /// not found.
    ///
    /// # Panics
    ///
    /// If the name has something else than lower-case letters, digits, `-` and `_`, or is empty.
    pub fn folder(&self, name: &str) -> Files {
        assert!(is_folder(name), "{name:?} is not the name of a folder");
        Files { folder: format!("{}{name}/", self.folder), ..self.clone() }
    }

    /// Whether files can be read and written: for a `ready_check`.
    pub async fn check(&self) -> Result<(), BoxError> {
        match self.store.head(&Path::from("nothing-is-here")).await {
            Ok(_) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Writes the file while the client sends it, and gives it a name of its own. If it does not arrive whole, or
    /// is refused, nothing of it stays.
    ///
    /// The file is there before the row in a table that knows it. If that row is not written, nobody knows the
    /// file: see [`sweep`](Files::sweep).
    pub async fn save(&self, mut part: Part<'_>) -> Result<Saved, AppError> {
        let kind = part.kind().await?;
        let size = match *self.place {
            Place::Disk(_) => DISK_PART,
            Place::S3(_) => S3_PART,
        };
        let key = format!("{}{:032x}", self.folder, rand::random::<u128>());
        let writer = BufWriter::with_capacity(self.store.clone(), Path::from(&*key), size).with_max_concurrency(AT_ONCE);
        let mut writing = Writing(Some(match *self.place {
            Place::Disk(_) => writer,
            Place::S3(_) => writer.with_attributes(Attributes::from_iter([(Attribute::ContentType, kind)])),
        }));
        let (mut hash, mut length) = (Sha256::new(), 0);
        while let Some(bytes) = part.chunk().await? {
            hash.update(&bytes);
            length += bytes.len() as u64;
            part.keep(length.min(((AT_ONCE + 1) * size) as u64) as usize)?;
            writing.writer().put(bytes).await.map_err(away)?;
        }
        writing.writer().shutdown().await.map_err(away)?;
        writing.0 = None;
        measure::add(&FILES_BYTES, &[("direction", "saved".into())], length as f64);
        let sha256 = hash.finalize().iter().map(|it| format!("{it:02x}")).collect();
        let name = part.client_name().unwrap_or_else(|| "file".into());
        Ok(Saved { key, name, kind: kind.into(), size: length, sha256 })
    }

    /// An answer with the file: 404 if it is not in this folder. Who may have it, the handler has to know.
    ///
    /// A browser saves it, or shows it in an `<img>`, and does not run what is in it.
    pub async fn open(&self, file: &Saved) -> Result<Response, AppError> {
        self.answer(&file.key, &file.kind, &file.name).await
    }

    pub(crate) async fn answer(&self, key: &str, kind: &str, name: &str) -> Result<Response, AppError> {
        let found = self.store.get(&self.path(key)?).await.map_err(away)?;
        let length = found.meta.size;
        let mut response = Response::new(Body::new(Reader(found.into_stream().boxed())));
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_LENGTH, length.into());
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_str(kind).map_err(AppError::internal)?);
        let disposition = HeaderValue::from_str(&link::disposition(name)).map_err(AppError::internal)?;
        headers.insert(header::CONTENT_DISPOSITION, disposition);
        for (name, value) in [
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CONTENT_SECURITY_POLICY, "default-src 'none'; sandbox"),
            (header::CACHE_CONTROL, "private, no-store"),
        ] {
            headers.insert(name, HeaderValue::from_static(value));
        }
        Ok(response)
    }

    /// An address where whoever has it can get the file until then, at most 7 days from now, without a sign-in:
    /// in the store itself, or, for a disk, at [`download`](crate::download).
    pub async fn link(&self, file: &Saved, lasts: Duration) -> Result<String, AppError> {
        let path = self.path(&file.key)?;
        if lasts > Duration::from_secs(7 * 24 * 60 * 60) {
            return Err(AppError::internal("a link can last 7 days at most"));
        }
        match &*self.place {
            Place::Disk(config) => Ok(link::sign(config, &file.key, &file.kind, &file.name, lasts)),
            Place::S3(store) => {
                let options = SignedUrlOptions::new().with_query([
                    ("response-content-type", file.kind.clone()),
                    ("response-content-disposition", link::disposition(&file.name)),
                ]);
                let link = store.signed_url_opts(Method::GET, &path, lasts, &options).await;
                Ok(link.map_err(away)?.into())
            }
        }
    }

    /// Removes the file, for ever. Nothing happens if it is not there any more.
    ///
    /// Do this after the transaction that forgets it, and not in it: that can still fail.
    pub async fn remove(&self, key: &str) -> Result<(), AppError> {
        match self.store.delete(&self.path(key)?).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(error) => Err(away(error)),
        }
    }

    /// **Removes the files of this folder, and of those in it, that nobody knows**, and gives how many these were.
    /// For a job, once a day or so.
    ///
    /// `known` gets up to 500 keys at a time, and gives back those that the application knows. An error of it, such
    /// as of the database, ends this before any of these is removed. Files that are younger than `older_than` are
    /// left alone, since a handler may be about to write their row: an hour is good.
    ///
    /// Only what [`save`](Files::save) has made is looked at: a file with any other name, such as `.DS_Store`, is
    /// not removed, and `known` does not get it. A file that cannot be removed is left for the next time, with a
    /// line in the log.
    ///
    /// On a disk this also removes what is left of files that a killed process was writing. In a bucket, a rule for
    /// incomplete multipart uploads does that.
    pub async fn sweep(
        &self,
        older_than: Duration,
        known: impl AsyncFn(&[String]) -> Result<Vec<String>, AppError>,
    ) -> Result<u64, AppError> {
        let before = SystemTime::now().checked_sub(older_than).ok_or_else(|| AppError::internal("before 1970"))?;
        let mut all = match &*self.place {
            Place::Disk(config) => on_disk(config.dir.clone(), self.folder.clone(), before),
            Place::S3(store) => {
                let old = move |it: ObjectMeta| {
                    (SystemTime::from(it.last_modified) < before).then(|| String::from(it.location))
                };
                let all = in_bucket(store.clone(), self.folder.clone()).map_err(away);
                all.try_filter_map(move |it| std::future::ready(Ok(old(it)))).boxed()
            }
        }
        .try_filter(|key| std::future::ready(is_ours(key)))
        .chunks(SWEEP);
        let (mut removed, mut failed) = (0, 0);
        while let Some(old) = all.next().await {
            let old: Vec<String> = old.into_iter().collect::<Result<_, _>>()?;
            let known: HashSet<String> = known(&old).await?.into_iter().collect();
            for key in old.iter().filter(|it| !known.contains(*it)) {
                match self.remove(key).await {
                    Ok(()) => removed += 1,
                    Err(error) => {
                        // If the store itself is away, so are the others.
                        self.check().await.map_err(away)?;
                        if failed == 0 {
                            tracing::warn!(key, ?error, "a file that nobody knows cannot be removed");
                        }
                        failed += 1;
                    }
                }
            }
        }
        if failed > 0 {
            tracing::warn!(failed, removed, "files that nobody knows are left");
        }
        Ok(removed)
    }

    /// 404 for what is not in this folder.
    fn path(&self, key: &str) -> Result<Path, AppError> {
        let is_name = |it: u8| it.is_ascii_lowercase() || it.is_ascii_digit() || b"-_/".contains(&it);
        if !key.starts_with(&self.folder) || !key.bytes().all(is_name) {
            return Err(AppError::not_found());
        }
        Path::parse(key).map_err(|_| AppError::not_found())
    }
}

fn s3(config: S3Config) -> object_store::Result<AmazonS3> {
    let is_plain = config.endpoint.as_deref().is_some_and(|it| it.starts_with("http://"));
    let options = ClientOptions::new().with_timeout(config.timeout).with_allow_http(is_plain);
    let retry = RetryConfig { max_retries: 3, retry_timeout: config.timeout, ..RetryConfig::default() };
    let mut store = AmazonS3Builder::new()
        .with_bucket_name(config.bucket)
        .with_region(config.region)
        .with_access_key_id(config.access_key)
        .with_secret_access_key(config.secret_key)
        .with_client_options(options)
        .with_retry(retry);
    if let Some(endpoint) = config.endpoint {
        store = store.with_endpoint(endpoint);
    }
    store.build()
}

/// Whether [`Files::save`] could have made this: folders, and a name of 128 bits.
fn is_ours(key: &str) -> bool {
    let (folders, name) = key.rsplit_once('/').map_or((None, key), |(folders, name)| (Some(folders), name));
    folders.is_none_or(|it| it.split('/').all(is_folder))
        && name.len() == 32
        && name.bytes().all(|it| matches!(it, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_folder(name: &str) -> bool {
    let is_name = |it: u8| it.is_ascii_lowercase() || it.is_ascii_digit() || it == b'-' || it == b'_';
    !name.is_empty() && name.bytes().all(is_name)
}

/// All in this folder of a bucket that can be from here, and more. It goes past names that `object_store` cannot have,
/// such as `a//b`, since each would end its own list.
fn in_bucket(store: AmazonS3, folder: String) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
    // Names from here begin with `-`, or with something behind `0`. Between the two is `/`, which `object_store` takes
    // away from the front of a name, so that nobody could tell where the next page begins.
    let dash = Next { after: String::new(), token: None, count: PAGE };
    let rest = Next { after: format!("{folder}0"), ..dash.clone() };
    let ranges = futures_util::stream::iter([(format!("{folder}-"), dash), (folder, rest)]);
    let pages = ranges.map(move |(prefix, first)| {
        let store = store.clone();
        futures_util::stream::try_unfold(Some(first), move |next| {
            let (store, prefix) = (store.clone(), prefix.clone());
            async move {
                match next {
                    Some(next) => page(&store, &prefix, next).await.map(Some),
                    None => Ok(None),
                }
            }
        })
    });
    pages.flatten().map_ok(|files| futures_util::stream::iter(files.into_iter().map(Ok))).try_flatten().boxed()
}

/// Where a page begins.
#[derive(Clone)]
struct Next {
    /// The last name before it.
    after: String,
    /// What the store said, unless a name was in the way.
    token: Option<String>,
    count: usize,
}

async fn page(store: &AmazonS3, prefix: &str, next: Next) -> object_store::Result<(Vec<ObjectMeta>, Option<Next>)> {
    let Next { after, token, count } = next;
    let options = PaginatedListOptions {
        offset: (token.is_none() && !after.is_empty()).then(|| after.clone()),
        page_token: token,
        max_keys: Some(count),
        ..PaginatedListOptions::default()
    };
    let again = |after, count| Ok((Vec::new(), Some(Next { after, token: None, count })));
    match store.list_paginated((!prefix.is_empty()).then_some(prefix), options).await {
        Ok(page) => {
            let files = page.result.objects;
            let (after, count) = match files.last() {
                Some(last) if *last.location.as_ref() > *after => (last.location.to_string(), (count * 2).min(PAGE)),
                // None, or it ended with a slash, which it has lost here.
                _ => (after, count),
            };
            Ok((files, page.page_token.map(|token| Next { after, token: Some(token), count })))
        }
        // What is in front of it is still to be read, so ever less at once, until it is the next.
        Err(object_store::Error::InvalidPath { .. }) if count > 1 => again(after, (count / 10).max(1)),
        Err(object_store::Error::InvalidPath { source }) => match behind(&source).filter(|it| *it > after) {
            Some(after) => again(after, 1),
            // The store does not begin where it is told to.
            None => Err(object_store::Error::InvalidPath { source }),
        },
        Err(error) => Err(error),
    }
}

/// A name after this one, and in front of all that can be from here.
fn behind(error: &object_store::path::Error) -> Option<String> {
    match error {
        // `0` comes right after `/`, so this is behind all in the folder without a name.
        object_store::path::Error::EmptySegment { path } => Some(format!("{}/0", path.split_once("//")?.0)),
        object_store::path::Error::BadSegment { path, .. } => Some(path.clone()),
        _ => None,
    }
}

/// The files in this folder that are old. Those that were not finished, it removes.
fn on_disk(dir: PathBuf, folder: String, before: SystemTime) -> BoxStream<'static, Result<String, AppError>> {
    let (send, receive) = mpsc::channel(SWEEP);
    let walk = tokio::task::spawn_blocking(move || {
        // Only the first has to be readable: the store may not be mounted.
        let mut folders = vec![(std::fs::read_dir(dir.join(&folder)), folder)];
        let mut is_first = true;
        while let Some((entries, folder)) = folders.pop() {
            let entries = match entries {
                Ok(it) => it,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) if is_first => return Err(error),
                Err(error) => {
                    tracing::warn!(folder, %error, "a folder with files cannot be read");
                    continue;
                }
            };
            is_first = false;
            // What fails here is gone in the meantime, or not from here.
            for entry in entries.flatten() {
                let (Ok(name), Ok(kind)) = (entry.file_name().into_string(), entry.file_type()) else { continue };
                if kind.is_dir() && is_folder(&name) {
                    folders.push((std::fs::read_dir(entry.path()), format!("{folder}{name}/")));
                } else if kind.is_file() && entry.metadata().and_then(|it| it.modified()).is_ok_and(|it| it < before) {
                    match name.split_once('#') {
                        // The store writes to such a name until the file is whole. It can have ended in the meantime.
                        Some((name, count)) if is_ours(name) && count.bytes().all(|it| it.is_ascii_digit()) => {
                            let _ = std::fs::remove_file(entry.path());
                        }
                        Some(_) => {}
                        None if send.blocking_send(Ok(format!("{folder}{name}"))).is_err() => return Ok(()),
                        None => {}
                    }
                }
            }
        }
        Ok(())
    });
    let end = async move {
        match walk.await {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(Err(AppError::internal(error))),
            Err(error) => Some(Err(AppError::internal(error))),
        }
    };
    let files = futures_util::stream::poll_fn({
        let mut receive = receive;
        move |cx| receive.poll_recv(cx)
    });
    files.chain(futures_util::stream::once(end).filter_map(std::future::ready)).boxed()
}

fn away(error: impl Into<BoxError>) -> AppError {
    let error = error.into();
    match error.downcast_ref() {
        Some(object_store::Error::NotFound { .. }) => AppError::not_found(),
        _ => AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause(error),
    }
}

/// A file that is not whole yet. If this is dropped before the end, such as because the client is gone, what is there
/// of it goes too.
struct Writing(Option<BufWriter>);

impl Writing {
    fn writer(&mut self) -> &mut BufWriter {
        self.0.as_mut().expect("it is taken at the end")
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        if let Some(mut writer) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                if let Err(error) = writer.abort().await {
                    tracing::warn!(%error, "a part of a file that did not arrive stays in the store");
                }
            });
        }
    }
}

struct Reader(Pin<Box<dyn Stream<Item = object_store::Result<Bytes>> + Send>>);

impl http_body::Body for Reader {
    type Data = Bytes;
    type Error = object_store::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        self.0.as_mut().poll_next(cx).map(|next| {
            next.map(|bytes| {
                bytes.map(|bytes| {
                    measure::add(&FILES_BYTES, &[("direction", "opened".into())], bytes.len() as f64);
                    Frame::data(bytes)
                })
            })
        })
    }
}
