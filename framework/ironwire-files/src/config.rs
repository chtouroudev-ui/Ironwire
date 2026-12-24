//! The settings of the store.

use ironwire_web::settings::{invalid, optional, required};
use std::io;
use std::path::PathBuf;
use std::time::Duration;

/// Where files are kept.
#[derive(Clone)]
pub enum FilesConfig {
    Disk(DiskConfig),
    S3(S3Config),
}

/// Files in a folder of this machine, which nobody else writes to.
#[derive(Clone)]
pub struct DiskConfig {
    /// `FILES_DIR`. It is made if it is not there. All instances of an application need the same one.
    pub dir: PathBuf,
    /// `FILES_KEY`: what the links of [`Files::link`](crate::Files::link) are signed with, at least 32
    /// characters that nobody can guess, the same for all instances.
    pub key: String,
    /// `FILES_LINKS`: where [`download`](crate::download) is, such as `/files` or
    /// `https://shop.example/files`. `/files`.
    pub links: String,
}

/// Files in a bucket of Amazon S3, or of another store that speaks the same.
#[derive(Clone)]
pub struct S3Config {
    /// `FILES_S3_BUCKET`. It has to be there.
    pub bucket: String,
    /// `FILES_S3_REGION`. `us-east-1`, which many others than Amazon expect.
    pub region: String,
    /// `FILES_S3_ENDPOINT`: the address of a store that is not Amazon's. Browsers have to reach it too, for
    /// links. With `http://`, files and the names in links go over the network as they are.
    pub endpoint: Option<String>,
    /// `FILES_S3_ACCESS_KEY` and `FILES_S3_SECRET_KEY`.
    pub access_key: String,
    pub secret_key: String,
    /// `FILES_S3_TIMEOUT_SECONDS`: how long one request to the store can take, each of which has at most 5 MiB
    /// of a file. 30.
    pub timeout: Duration,
}

impl std::fmt::Debug for FilesConfig {
    /// Without the keys.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FilesConfig::Disk(disk) => {
                f.debug_struct("Disk").field("dir", &disk.dir).field("links", &disk.links).finish_non_exhaustive()
            }
            FilesConfig::S3(s3) => {
                let mut debug = f.debug_struct("S3");
                debug.field("bucket", &s3.bucket).field("region", &s3.region).field("endpoint", &s3.endpoint);
                debug.finish_non_exhaustive()
            }
        }
    }
}

impl DiskConfig {
    pub fn new(dir: impl Into<PathBuf>, key: impl Into<String>) -> DiskConfig {
        DiskConfig { dir: dir.into(), key: key.into(), links: "/files".into() }
    }
}

impl S3Config {
    pub fn new(bucket: impl Into<String>, access_key: impl Into<String>, secret_key: impl Into<String>) -> S3Config {
        S3Config {
            bucket: bucket.into(),
            region: "us-east-1".into(),
            endpoint: None,
            access_key: access_key.into(),
            secret_key: secret_key.into(),
            timeout: Duration::from_secs(30),
        }
    }
}

impl FilesConfig {
    /// The settings from environment variables: those of a disk, or those of S3. An error names the variable, and
    /// not its value.
    pub fn from_env() -> io::Result<FilesConfig> {
        FilesConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<FilesConfig> {
        let dir = optional::<PathBuf>(&variable, "FILES_DIR")?;
        let bucket = optional::<String>(&variable, "FILES_S3_BUCKET")?;
        match (dir, bucket) {
            (Some(dir), None) => {
                let mut config = DiskConfig::new(dir, required(&variable, "FILES_KEY")?);
                if config.key.len() < 32 {
                    return Err(invalid("FILES_KEY needs at least 32 characters: openssl rand -hex 32"));
                }
                if let Some(links) = optional(&variable, "FILES_LINKS")? {
                    config.links = links;
                }
                Ok(FilesConfig::Disk(config))
            }
            (None, Some(bucket)) => {
                let (access, secret) = ("FILES_S3_ACCESS_KEY", "FILES_S3_SECRET_KEY");
                let mut config = S3Config::new(bucket, required(&variable, access)?, required(&variable, secret)?);
                if let Some(region) = optional(&variable, "FILES_S3_REGION")? {
                    config.region = region;
                }
                config.endpoint = optional(&variable, "FILES_S3_ENDPOINT")?;
                match optional(&variable, "FILES_S3_TIMEOUT_SECONDS")? {
                    Some(0) => return Err(invalid("FILES_S3_TIMEOUT_SECONDS must be at least 1")),
                    it => config.timeout = it.map_or(config.timeout, Duration::from_secs),
                }
                Ok(FilesConfig::S3(config))
            }
            (None, None) => Err(invalid("neither FILES_DIR nor FILES_S3_BUCKET is set: files need a place")),
            (Some(_), Some(_)) => Err(invalid("FILES_DIR and FILES_S3_BUCKET are both set: files have one place")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables() {
        let from = |set: &[(&str, &str)]| {
            FilesConfig::from_variables(|name| set.iter().find(|it| it.0 == name).map(|it| it.1.to_string()))
        };
        let (dir, key) = (("FILES_DIR", "/data"), ("FILES_KEY", "hunter2-hunter2-hunter2-hunter2-"));
        let FilesConfig::Disk(disk) = from(&[dir, key]).unwrap() else { panic!() };
        assert_eq!((disk.dir.to_str(), disk.links.as_str()), (Some("/data"), "/files"));
        let s3 = [("FILES_S3_BUCKET", "b"), ("FILES_S3_ACCESS_KEY", "hunter2"), ("FILES_S3_SECRET_KEY", "hunter2")];
        let FilesConfig::S3(config) = from(&s3).unwrap() else { panic!() };
        assert_eq!((config.region.as_str(), config.endpoint, config.timeout.as_secs()), ("us-east-1", None, 30));
        for good in [&[dir, key][..], &s3] {
            assert!(!format!("{:?}", from(good).unwrap()).contains("hunter2"));
        }
        let short = ("FILES_KEY", "hunter2");
        let zero = [s3[0], s3[1], s3[2], ("FILES_S3_TIMEOUT_SECONDS", "0")];
        for bad in [&[][..], &[dir], &[dir, short], &s3[..2], &[dir, key, s3[0]], &zero] {
            let error = from(bad).unwrap_err().to_string();
            assert!(error.contains("FILES_") && !error.contains("hunter2"), "{error}");
        }
    }
}
