//! Links to files on a disk, which end at some time.

use crate::config::DiskConfig;
use crate::store::{Files, Place};
use hmac::{Hmac, KeyInit, Mac};
use ironwire_web::{AppError, Query, Response, State, StatusCode};
use serde::Deserialize;
use sha2::Sha256;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The end of a link.
#[derive(Deserialize)]
pub struct Signed {
    key: String,
    kind: String,
    name: String,
    /// In seconds since 1970.
    until: u64,
    signature: String,
}

/// The handler of the links of files on a disk: `route("/files", get(download))`. With a store that speaks S3 its links
/// lead there, and nobody needs this.
///
/// **Without a sign-in**: who has the link has the file, until the link ends. Leave this route out of a layer that asks
/// for a user.
pub async fn download(State(files): State<Files>, Query(link): Query<Signed>) -> Result<Response, AppError> {
    let Place::Disk(config) = &*files.place else { return Err(AppError::not_found()) };
    let forbidden = |why| AppError::new(StatusCode::FORBIDDEN).with_detail(why);
    let signature = from_hex(&link.signature).ok_or_else(|| forbidden("The link is not valid."))?;
    let expected = mac(config, &link.key, &link.kind, &link.name, link.until);
    // In a time that says nothing about the signature.
    expected.verify_slice(&signature).map_err(|_| forbidden("The link is not valid."))?;
    if link.until < now() {
        return Err(forbidden("The link has ended."));
    }
    files.answer(&link.key, &link.kind, &link.name).await
}

pub(crate) fn sign(config: &DiskConfig, key: &str, kind: &str, name: &str, lasts: Duration) -> String {
    let until = now() + lasts.as_secs();
    let signature = mac(config, key, kind, name, until).finalize().into_bytes();
    let signature: String = signature.iter().map(|it| format!("{it:02x}")).collect();
    let [key, kind, name] = [key, kind, name].map(escaped);
    format!("{}?key={key}&kind={kind}&name={name}&until={until}&signature={signature}", config.links)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(u64::MAX, |it| it.as_secs())
}

fn mac(config: &DiskConfig, key: &str, kind: &str, name: &str, until: u64) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(config.key.as_bytes()).expect("a key can have any length");
    mac.update(b"ironwire-files link 1");
    // With their lengths, so that no other three give the same bytes.
    for part in [key, kind, name] {
        mac.update(&(part.len() as u64).to_be_bytes());
        mac.update(part.as_bytes());
    }
    mac.update(&until.to_be_bytes());
    mac
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    if text.len() != 64 || !text.bytes().all(|it| it.is_ascii_hexdigit()) {
        return None;
    }
    (0..32).map(|at| u8::from_str_radix(&text[2 * at..2 * at + 2], 16).ok()).collect()
}

fn escaped(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' | b'-' | b'.' | b'_' | b'~' => out.push(byte.into()),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Has a browser save the file under this name (RFC 6266): in ASCII for old ones, and then as it is.
pub(crate) fn disposition(name: &str) -> String {
    let is_plain = |it: char| it.is_ascii_graphic() && !matches!(it, '"' | '\\' | '%') || it == ' ';
    let plain: String = name.chars().map(|it| if is_plain(it) { it } else { '_' }).collect();
    format!("attachment; filename=\"{plain}\"; filename*=UTF-8''{}", escaped(name))
}
