//! The hashes that bind the entries to each other.

use crate::read::Record;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use std::fmt;
use std::str::FromStr;

pub(crate) const FIRST: [u8; 32] = [0; 32];

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|it| format!("{it:02x}")).collect()
}

pub(crate) fn from_hex(text: &str) -> Option<[u8; 32]> {
    let mut all = [0; 32];
    if text.len() != 64 || !text.bytes().all(|it| it.is_ascii_hexdigit()) {
        return None;
    }
    for (at, byte) in all.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * at..2 * at + 2], 16).ok()?;
    }
    Some(all)
}

/// Of an entry at a position, and of the hash before it.
pub(crate) fn hash(key: &[u8], before: &[u8; 32], position: i64, it: &Record) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("any length will do");
    mac.update(b"ironwire-audit 1");
    mac.update(before);
    mac.update(&position.to_be_bytes());
    mac.update(&it.id.to_be_bytes());
    let texts =
        [&it.tenant, &it.at, &it.issuer, &it.actor, &it.via, &it.action, &it.kind, &it.item, &it.request, &it.changes];
    for text in texts {
        // With its length, so that no letter can go from one to the next.
        mac.update(&(text.len() as u64).to_be_bytes());
        mac.update(text.as_bytes());
    }
    mac.finalize().into_bytes().into()
}

/// The last entry of a chain. Kept in another place, it shows whether later somebody has taken entries from the
/// end, or has written another chain. As a text: `tenant 1204 8f3c...`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    pub tenant: String,
    pub position: i64,
    pub(crate) hash: [u8; 32],
}

impl fmt::Display for Head {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {}", self.tenant, self.position, hex(&self.hash))
    }
}

impl FromStr for Head {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Head, &'static str> {
        let read = || {
            let (rest, hash) = text.rsplit_once(' ')?;
            // The tenant can have anything in its name, or be empty.
            let (tenant, position) = rest.rsplit_once(' ')?;
            Some(Head { tenant: tenant.into(), position: position.parse().ok()?, hash: from_hex(hash)? })
        };
        read().ok_or("not a head of an audit log")
    }
}

/// What was verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checked {
    /// The position of the first entry. It is above 1 if older ones were deleted, since they were too old.
    pub first: i64,
    /// The last one. None if there is no entry.
    pub head: Option<Head>,
    /// How many are not in the chain yet, which says nothing about them. More than a few mean that no
    /// `Audit::start` runs.
    pub waiting: i64,
}

/// Something is wrong with the log: somebody has changed it, or the key is another one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Broken {
    /// The entry at this position is not the one that was written, or the one before it is not.
    Changed { position: i64 },
    /// There is none at this position.
    Missing { position: i64 },
    /// This entry is there, and in no chain.
    Unchained { id: i64 },
    /// The chain ends before the head, or had something else at its position.
    OtherHead { position: i64 },
}

impl fmt::Display for Broken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Broken::Changed { position } => write!(f, "the audit log is not what was written, from position {position}"),
            Broken::Missing { position } => write!(f, "the audit log has no entry at position {position}"),
            Broken::Unchained { id } => write!(f, "the entry {id} of the audit log was put in from outside, or taken out of the chain"),
            Broken::OtherHead { position } => write!(f, "the audit log does not have the known hash at position {position}"),
        }
    }
}

impl std::error::Error for Broken {}

/// Goes along a chain.
pub(crate) struct Walk<'a> {
    key: &'a [u8],
    tenant: String,
    before: [u8; 32],
    next: i64,
    first: i64,
    known: Option<&'a Head>,
    /// The end of what was deleted does not have the known hash.
    is_other: bool,
}

impl<'a> Walk<'a> {
    /// `forgotten` is the last position that was deleted, with its hash.
    pub fn new(key: &'a [u8], tenant: &str, forgotten: Option<(i64, [u8; 32])>, known: Option<&'a Head>) -> Walk<'a> {
        let (position, before) = forgotten.unwrap_or((0, FIRST));
        // What was known of a part that is deleted cannot be compared any more, except at its very end.
        let known = known.filter(|it| it.position >= position.max(1));
        let is_other = known.is_some_and(|it| it.position == position && it.hash != before);
        Walk { key, tenant: tenant.into(), before, next: position + 1, first: position + 1, known, is_other }
    }

    pub fn step(&mut self, position: i64, entry: Option<&Record>, found: &[u8]) -> Result<(), Broken> {
        if position != self.next {
            return Err(Broken::Missing { position: self.next });
        }
        let entry = entry.ok_or(Broken::Missing { position })?;
        let hash = hash(self.key, &self.before, position, entry);
        if hash != *found || entry.tenant != self.tenant {
            return Err(Broken::Changed { position });
        }
        if self.known.is_some_and(|it| it.position == position && it.hash != hash) {
            return Err(Broken::OtherHead { position });
        }
        (self.before, self.next) = (hash, position + 1);
        Ok(())
    }

    pub fn end(self) -> Result<Checked, Broken> {
        let last = self.next - 1;
        if let Some(known) = self.known
            && (known.position > last || self.is_other)
        {
            return Err(Broken::OtherHead { position: known.position });
        }
        let head = (last > 0).then_some(Head { tenant: self.tenant, position: last, hash: self.before });
        Ok(Checked { first: self.first, head, waiting: 0 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heads_as_text() {
        for tenant in ["", "shop 7", "a"] {
            let head = Head { tenant: tenant.into(), position: 12, hash: [7; 32] };
            assert_eq!(head.to_string().parse(), Ok(head));
        }
        for text in ["", "a 1", "a x 07", &format!("a 1 {}", "é".repeat(32)), &format!("a 1 {}", "+7".repeat(32))] {
            assert!(text.parse::<Head>().is_err(), "{text}");
        }
    }

    #[test]
    fn each_field_counts() {
        let record = Record {
            id: 1, tenant: "a".into(), at: "b".into(), issuer: "c".into(), actor: "d".into(), via: "e".into(),
            action: "f".into(), kind: "g".into(), item: "h".into(), request: "i".into(), changes: "j".into(),
        };
        let is = |it: &Record| hash(b"key", &FIRST, 1, it);
        let whole = is(&record);
        let changes: [fn(&mut Record); 12] = [
            |it| it.id = 2, |it| it.tenant.push('x'), |it| it.at.push('x'), |it| it.issuer.push('x'),
            |it| it.actor.push('x'), |it| it.via.push('x'), |it| it.action.push('x'), |it| it.kind.push('x'),
            |it| it.item.push('x'), |it| it.request.push('x'), |it| it.changes.push('x'),
            // A letter that goes from one to the next.
            |it| (it.kind, it.item) = ("gh".into(), "".into()),
        ];
        for change in changes {
            let mut other = record.clone();
            change(&mut other);
            assert_ne!(is(&other), whole, "{other:?}");
        }
        assert_ne!(hash(b"other", &FIRST, 1, &record), whole);
        assert_ne!(hash(b"key", &[1; 32], 1, &record), whole);
        assert_ne!(hash(b"key", &FIRST, 2, &record), whole);
    }
}
