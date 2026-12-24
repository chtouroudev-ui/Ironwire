#![no_main]
//! The cookies of a request, and values that a browser keeps sealed. Nothing opens but what was
//! sealed with this key for this purpose.

use http::{HeaderMap, HeaderValue, header};
use ironwire_security::SessionKey;
use ironwire_security::fuzzing::{cookie_of, open, seal};
use libfuzzer_sys::fuzz_target;
use std::sync::LazyLock;

static KEY: LazyLock<SessionKey> = LazyLock::new(|| "00112233445566778899aabbccddeeff".repeat(2).parse().unwrap());
/// Nothing is ever sealed with this one: the fuzzer finds sealed values in the memory of this process,
/// and tries them.
static UNUSED: LazyLock<SessionKey> = LazyLock::new(|| "5a".repeat(32).parse().unwrap());

fuzz_target!(|input: (u8, u16, u8, &[u8])| {
    let (kind, at, change, bytes) = input;
    if let Ok(text) = std::str::from_utf8(bytes) {
        let _ = text.parse::<SessionKey>();
        assert_eq!(open(&UNUSED, b"login", text), None, "nobody has sealed this");
    }
    // One that was sealed, with one character changed.
    let sealed = seal(&KEY, b"login", bytes);
    assert_eq!(open(&KEY, b"login", &sealed).as_deref(), Some(bytes));
    assert_eq!(open(&KEY, b"other", &sealed), None);
    let mut other = sealed.clone().into_bytes();
    let at = usize::from(at) % other.len();
    other[at] = change & 0x7f;
    if other != sealed.as_bytes() {
        assert_eq!(open(&KEY, b"login", std::str::from_utf8(&other).unwrap()), None, "{sealed} at {at}");
    }

    let mut headers = HeaderMap::new();
    for line in bytes.split(|it| *it == b'\n') {
        if let Ok(value) = HeaderValue::from_bytes(line) {
            headers.append(header::COOKIE, value);
        }
    }
    let name = if kind & 1 == 0 { "__Host-session" } else { "__Host-login" };
    if let Some(value) = cookie_of(&headers, name) {
        assert!(!value.is_empty());
        // It is in the request, under this name.
        let text = String::from_utf8_lossy(bytes);
        let is_there = text.split(['\n', ';']).any(|it| {
            it.split_once('=').is_some_and(|(key, rest)| key.trim() == name && rest.trim() == value)
        });
        assert!(is_there, "{value:?} in {text:?}");
    }
});
