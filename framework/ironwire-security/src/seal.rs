//! Values that a browser keeps for the application, and can neither read nor
//! change. The cryptography is AES-256-GCM-SIV of `aws-lc-rs`, which draws the
//! nonces too; with this algorithm, one that comes twice does not give the key
//! away.

use aws_lc_rs::aead::{AES_256_GCM_SIV, Aad, NONCE_LEN, Nonce, RandomizedNonceKey};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use std::fmt;
use std::str::FromStr;

/// The longest cookie that browsers have to accept.
const MOST: usize = 4096;

/// A key for what browsers keep for the application: 32 random bytes, written
/// as 64 hexadecimal digits. `openssl rand -hex 32` makes one.
#[derive(Clone)]
pub struct SessionKey([u8; 32]);

impl SessionKey {
    pub fn random() -> SessionKey {
        let mut key = [0; 32];
        aws_lc_rs::rand::fill(&mut key).expect("the system has random numbers");
        SessionKey(key)
    }
}

/// Without the key.
impl fmt::Debug for SessionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionKey")
    }
}

/// Without what was given, which may be nearly a key.
#[derive(Debug)]
pub struct NotAKey;

impl fmt::Display for NotAKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a key has 64 hexadecimal digits, as `openssl rand -hex 32` makes them")
    }
}

impl std::error::Error for NotAKey {}

impl FromStr for SessionKey {
    type Err = NotAKey;

    fn from_str(text: &str) -> Result<SessionKey, NotAKey> {
        if text.len() != 64 || !text.bytes().all(|it| it.is_ascii_hexdigit()) {
            return Err(NotAKey);
        }
        let mut key = [0; 32];
        for (at, byte) in key.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[2 * at..2 * at + 2], 16).map_err(|_| NotAKey)?;
        }
        Ok(SessionKey(key))
    }
}

/// Encrypts with the first key, and decrypts with any.
pub(crate) struct Seals(Vec<RandomizedNonceKey>);

impl Seals {
    pub fn new(keys: &[SessionKey]) -> Seals {
        let key = |it: &SessionKey| RandomizedNonceKey::new(&AES_256_GCM_SIV, &it.0).expect("the key has 32 bytes");
        Seals(keys.iter().map(key).collect())
    }

    /// Text for a cookie. It can only be opened for the same purpose.
    pub fn seal(&self, purpose: &[u8], value: &[u8]) -> Option<String> {
        let mut sealed = value.to_vec();
        let nonce = self.0.first()?.seal_in_place_append_tag(Aad::from(purpose), &mut sealed).ok()?;
        Some(URL_SAFE_NO_PAD.encode([nonce.as_ref(), &*sealed].concat()))
    }

    /// The value, if one of the keys has sealed it for this purpose and nobody
    /// has changed it.
    pub fn open(&self, purpose: &[u8], text: &str) -> Option<Vec<u8>> {
        if text.len() > MOST {
            return None;
        }
        let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
        let (nonce, sealed) = bytes.split_at_checked(NONCE_LEN)?;
        self.0.iter().find_map(|key| {
            let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
            // Each key needs a copy, since a failure spoils it.
            let mut sealed = sealed.to_vec();
            key.open_in_place(nonce, Aad::from(purpose), &mut sealed).ok().map(|it| it.to_vec())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_was_sealed_opens() {
        let (old, new) = (SessionKey::random(), SessionKey::random());
        let before = Seals::new(std::slice::from_ref(&old));
        let sealed = before.seal(b"a", b"value").unwrap();
        assert_eq!(before.open(b"a", &sealed).unwrap(), b"value");
        // Not twice the same.
        assert_ne!(before.seal(b"a", b"value").unwrap(), sealed);
        assert!(before.open(b"b", &sealed).is_none());
        for at in 0..sealed.len() {
            let mut other = sealed.clone().into_bytes();
            other[at] = if other[at] == b'A' { b'B' } else { b'A' };
            assert!(before.open(b"a", std::str::from_utf8(&other).unwrap()).is_none(), "{at}");
            assert!(before.open(b"a", &sealed[..at]).is_none(), "{at}");
        }
        assert!(before.open(b"a", &"A".repeat(5000)).is_none());

        // While keys change, both are good. Then the old one is not.
        let during = Seals::new(&[new.clone(), old]);
        let after = Seals::new(&[new]);
        assert_eq!(during.open(b"a", &sealed).unwrap(), b"value");
        assert!(after.open(b"a", &sealed).is_none());
        assert_eq!(after.open(b"a", &during.seal(b"a", b"more").unwrap()).unwrap(), b"more");
    }

    #[test]
    fn keys() {
        let text = "0123456789abcdefABCDEF".repeat(3)[..64].to_string();
        let key: SessionKey = text.parse().unwrap();
        assert_eq!(key.0[..4], [0x01, 0x23, 0x45, 0x67]);
        assert_eq!(format!("{key:?}"), "SessionKey");
        for bad in ["", "secret", &text[1..], &format!("+{}", &text[1..]), &format!("{text}0"), &"é".repeat(32)] {
            let error = bad.parse::<SessionKey>().unwrap_err().to_string();
            assert!(bad.is_empty() || !error.contains(bad), "{error}");
        }
    }
}
