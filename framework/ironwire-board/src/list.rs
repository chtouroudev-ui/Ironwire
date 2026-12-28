//! Which applications there are, and where.

use http::{HeaderValue, Uri};
use ironwire_web::settings::invalid;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

/// What stays as it is in a query. The rest is encoded.
const PLAIN: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.');
/// How many instances there can be: each is asked by itself.
const MOST: usize = 1000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    grafana: Option<String>,
    applications: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    addresses: Vec<String>,
    token_file: Option<PathBuf>,
}

/// The applications that a board shows.
#[derive(Debug)]
pub struct List {
    pub(crate) all: Vec<Listed>,
}

pub(crate) struct Listed {
    pub name: String,
    /// Such as `http://10.0.0.7:8090`.
    pub addresses: Vec<String>,
    /// What to send as `Authorization`.
    pub token: Option<HeaderValue>,
    pub dashboard: Option<String>,
}

/// Without the token.
impl std::fmt::Debug for Listed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut out = f.debug_struct("Listed");
        out.field("name", &self.name).field("addresses", &self.addresses).finish_non_exhaustive()
    }
}

impl List {
    /// Reads a file such as this one. Each address is that of an `ironwire-manage`, without a path. The token of an application
    /// is in a file of its own, whose path starts at the folder of the list, so that no secret is in the list.
    ///
    /// ```json
    /// {
    ///   "grafana": "https://grafana.example.com",
    ///   "applications": [
    ///     { "name": "shop", "addresses": ["http://10.0.0.7:8090", "http://10.0.0.8:8090"], "token_file": "shop.token" },
    ///     { "name": "mails", "addresses": ["http://127.0.0.1:8091"] }
    ///   ]
    /// }
    /// ```
    ///
    /// The name should be the one that the application has in Grafana (`OTEL_SERVICE_NAME`): the link goes there.
    pub fn read(path: impl AsRef<Path>) -> io::Result<List> {
        let path = path.as_ref();
        let wrong = |what: String| invalid(format!("{}: {what}", path.display()));
        let text = std::fs::read_to_string(path).map_err(|it| wrong(it.to_string()))?;
        let file: File = serde_json::from_str(&text).map_err(|it| wrong(it.to_string()))?;
        let grafana = file.grafana.map(|it| address(&it, true).map_err(&wrong)).transpose()?;
        let (mut names, mut addresses) = (HashSet::new(), HashSet::new());
        let mut all = Vec::new();
        for entry in file.applications {
            let wrong = |what: String| wrong(format!("the application {:?} {what}", entry.name));
            if entry.name.trim().is_empty() || entry.name.len() > 100 {
                return Err(wrong("needs a name of at most 100 bytes".into()));
            }
            if !names.insert(entry.name.clone()) {
                return Err(wrong("is there twice".into()));
            }
            if entry.addresses.is_empty() {
                return Err(wrong("has no address".into()));
            }
            let mut its = Vec::new();
            for it in &entry.addresses {
                let it = address(it, false).map_err(&wrong)?;
                if !addresses.insert(it.clone()) {
                    return Err(wrong(format!("has the address {it}, which is there already")));
                }
                its.push(it);
            }
            let token = entry.token_file.as_ref().map(|it| {
                let it = path.parent().unwrap_or(Path::new("")).join(it);
                let text = std::fs::read_to_string(&it).map_err(|error| wrong(format!("{}: {error}", it.display())))?;
                let token = HeaderValue::try_from(format!("Bearer {}", text.trim()));
                let mut token = token.map_err(|_| wrong(format!("{} has no token in it", it.display())))?;
                token.set_sensitive(true);
                Ok::<_, io::Error>(token)
            });
            let token = token.transpose()?;
            let dashboard = grafana
                .as_ref()
                .map(|it| format!("{it}/d/ironwire-overview?var-job={}", utf8_percent_encode(&entry.name, PLAIN)));
            all.push(Listed { name: entry.name, addresses: its, token, dashboard });
        }
        match addresses.len() {
            0 => Err(wrong("there is no application".into())),
            1..=MOST => Ok(List { all }),
            _ => Err(wrong(format!("there are more than {MOST} addresses"))),
        }
    }
}

/// Without a `/` at the end. Only the one of Grafana can have a path.
fn address(text: &str, can_have_path: bool) -> Result<String, String> {
    let why = || format!("has {text:?}, which is no address such as http://127.0.0.1:8090");
    let uri: Uri = text.parse().map_err(|_| why())?;
    let is_http = matches!(uri.scheme_str(), Some("http" | "https"));
    let is_plain = uri.authority().is_some_and(|it| !it.as_str().contains('@') && !it.host().is_empty());
    let is_short = uri.query().is_none() && !text.contains('#') && (can_have_path || uri.path() == "/");
    if is_http && is_plain && is_short { Ok(text.trim_end_matches('/').to_string()) } else { Err(why()) }
}
