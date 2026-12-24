//! One entry, before it is written.

use ironwire_web::{AppError, RequestId};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Display;

/// The longest text in `changes`. Of a longer one, only its length and its hash are kept.
const MOST_TEXT: usize = 2048;
/// The longest `changes`.
pub(crate) const MOST: usize = 256 * 1024;

/// Who did what to what.
#[derive(Clone, Debug)]
pub struct Entry {
    pub(crate) tenant: String,
    pub(crate) issuer: String,
    pub(crate) actor: String,
    pub(crate) via: String,
    pub(crate) action: String,
    pub(crate) kind: String,
    pub(crate) item: String,
    pub(crate) request: String,
    pub(crate) changes: Map<String, Value>,
}

impl Entry {
    /// A user did it. `action` is a word that stays the same, such as `note.changed`.
    #[cfg(feature = "security")]
    pub fn by(user: &ironwire_security::AuthUser, action: &str) -> Entry {
        Entry::by_id(user.issuer(), user.subject(), action)
    }

    /// Somebody did it whom something other than `ironwire-security` knows: `issuer` says who they are.
    pub fn by_id(issuer: &str, actor: &str, action: &str) -> Entry {
        Entry {
            tenant: String::new(),
            issuer: issuer.into(),
            actor: actor.into(),
            via: "http".into(),
            action: action.into(),
            kind: String::new(),
            item: String::new(),
            request: String::new(),
            changes: Map::new(),
        }
    }

    /// The application did it by itself: `name` is that of a job, or of the handler of an event.
    pub fn by_itself(name: &str, action: &str) -> Entry {
        Entry::by_id("", name, action).via(name)
    }

    /// What they came through, if it is not `http`.
    pub fn via(mut self, text: &str) -> Entry {
        self.via = text.into();
        self
    }

    /// What was changed: a kind of thing, and which one.
    pub fn on(mut self, kind: &str, item: impl Display) -> Entry {
        (self.kind, self.item) = (kind.into(), item.to_string());
        self
    }

    /// The fields that are not the same, with what they were and what they are.
    pub fn changed(self, before: &impl Serialize, after: &impl Serialize) -> Result<Entry, AppError> {
        let (before, after) = (fields(before)?, fields(after)?);
        Ok(self.differ(before, after))
    }

    /// All fields of what is new.
    pub fn created(self, it: &impl Serialize) -> Result<Entry, AppError> {
        let after = fields(it)?;
        Ok(self.differ(Map::new(), after))
    }

    /// All fields of what is gone.
    pub fn deleted(self, it: &impl Serialize) -> Result<Entry, AppError> {
        let before = fields(it)?;
        Ok(self.differ(before, Map::new()))
    }

    fn differ(mut self, mut before: Map<String, Value>, after: Map<String, Value>) -> Entry {
        for (name, to) in after {
            match before.remove(&name) {
                Some(from) if from == to => {}
                Some(from) => drop(self.changes.insert(name, json!({ "from": from, "to": to }))),
                None => drop(self.changes.insert(name, json!({ "to": to }))),
            }
        }
        for (name, from) in before {
            self.changes.insert(name, json!({ "from": from }));
        }
        self
    }

    /// Something else to know about it, such as why.
    pub fn with(mut self, name: &str, value: impl Serialize) -> Result<Entry, AppError> {
        self.changes.insert(name.into(), serde_json::to_value(value).map_err(AppError::internal)?);
        Ok(self)
    }

    /// The request that it came with, whose ID is in the log of the application too.
    pub fn request(mut self, id: &RequestId) -> Entry {
        self.request = id.0.to_string();
        self
    }

    /// The customer whose entry it is, in an application with several. Each has a chain of its own.
    pub fn tenant(mut self, name: &str) -> Entry {
        self.tenant = name.into();
        self
    }
}

fn fields(it: &impl Serialize) -> Result<Map<String, Value>, AppError> {
    match serde_json::to_value(it).map_err(AppError::internal)? {
        Value::Object(it) => Ok(it),
        Value::Null => Ok(Map::new()),
        _ => Err(AppError::internal("only something with fields can be compared: a struct or a map")),
    }
}

/// Which fields are not written, by their names.
#[derive(Clone, Debug, Default)]
pub(crate) struct Hidden {
    pub more: Vec<String>,
    pub shown: Vec<String>,
}

const SECRETS: [&str; 11] = [
    "password", "passwd", "passphrase", "secret", "token", "apikey", "privatekey", "authorization", "cookie",
    "credential", "sessionid",
];

impl Hidden {
    fn has(&self, name: &str) -> bool {
        // `apiKey`, `api_key` and `api-key` are the same.
        let plain: String = name.chars().filter(|it| it.is_alphanumeric()).flat_map(char::to_lowercase).collect();
        if self.shown.iter().any(|it| it == name) {
            return false;
        }
        self.more.iter().any(|it| it == name) || SECRETS.iter().any(|it| plain.contains(it))
    }

    /// Takes out what is hidden, however deep, and shortens what is long. That a hidden field has changed is
    /// still to be seen.
    pub fn clean(&self, changes: &mut Map<String, Value>) {
        for (name, value) in changes {
            if self.has(name) {
                hide(value);
            } else {
                self.clean_value(value);
            }
        }
    }

    fn clean_value(&self, value: &mut Value) {
        match value {
            Value::Object(all) => self.clean(all),
            Value::Array(all) => all.iter_mut().for_each(|it| self.clean_value(it)),
            Value::String(text) if text.len() > MOST_TEXT => {
                let hash = crate::chain::hex(&Sha256::digest(&*text));
                *text = format!("({} bytes, SHA-256 {hash})", text.len());
            }
            _ => {}
        }
    }
}

fn hide(value: &mut Value) {
    match value {
        // `from` and `to` stay, so that one sees whether it was set, changed or removed.
        Value::Object(all) if all.keys().all(|it| it == "from" || it == "to") => all.values_mut().for_each(cover),
        _ => cover(value),
    }
}

fn cover(value: &mut Value) {
    if !value.is_null() {
        *value = "(hidden)".into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cleaned(entry: Entry, hidden: &Hidden) -> Value {
        let mut changes = entry.changes;
        hidden.clean(&mut changes);
        changes.into()
    }

    fn entry() -> Entry {
        Entry::by_id("", "ada", "x")
    }

    #[test]
    fn only_what_is_not_the_same() {
        let (before, after) = (json!({ "a": 1, "b": 2, "c": null }), json!({ "a": 1, "b": 3, "d": [] }));
        let changes = cleaned(entry().changed(&before, &after).unwrap(), &Hidden::default());
        assert_eq!(changes, json!({ "b": { "from": 2, "to": 3 }, "c": { "from": null }, "d": { "to": [] } }));
        let both = [entry().created(&after), entry().deleted(&after)].map(|it| cleaned(it.unwrap(), &Hidden::default()));
        assert_eq!(both[0]["b"], json!({ "to": 3 }));
        assert_eq!(both[1]["b"], json!({ "from": 3 }));
        assert!(entry().created(&[1]).is_err());
        assert_eq!(cleaned(entry().created(&None::<Vec<i32>>).unwrap(), &Hidden::default()), json!({}));
    }

    #[test]
    fn no_secrets() {
        let hidden = Hidden { more: vec!["iban".into()], shown: vec!["token_count".into()] };
        let before = json!({ "passwordHash": "a", "iban": "b", "token_count": 1, "deep": [{ "Api-Key": "c", "x": 1 }], "secret": null });
        let after = json!({ "passwordHash": "d", "iban": "e", "token_count": 2, "deep": [{ "Api-Key": "f", "x": 2 }], "secret": "g" });
        let changes = cleaned(entry().changed(&before, &after).unwrap().with("cookie", "h").unwrap(), &hidden);
        let is = |it: &str| json!({ "from": it, "to": it });
        assert_eq!(changes["passwordHash"], is("(hidden)"));
        assert_eq!(changes["iban"], is("(hidden)"));
        assert_eq!(changes["token_count"], json!({ "from": 1, "to": 2 }));
        assert_eq!(changes["deep"]["to"], json!([{ "Api-Key": "(hidden)", "x": 2 }]));
        assert_eq!(changes["secret"], json!({ "from": null, "to": "(hidden)" }));
        assert_eq!(changes["cookie"], "(hidden)");
        // Something with a secret name that is not a text, and what only looks like a change.
        let odd = entry().with("credentials", json!({ "to": "x", "user": "y" })).unwrap().with("secret", json!({ "to": ["x"] }));
        assert_eq!(cleaned(odd.unwrap(), &hidden), json!({ "credentials": "(hidden)", "secret": { "to": "(hidden)" } }));
    }

    #[test]
    fn long_texts() {
        let (short, long) = ("x".repeat(MOST_TEXT), "x".repeat(MOST_TEXT + 1));
        let changes = cleaned(entry().with("a", &short).unwrap().with("b", [&long]).unwrap(), &Hidden::default());
        assert_eq!(changes["a"], *short);
        assert!(changes["b"][0].as_str().unwrap().starts_with("(2049 bytes, SHA-256 "));
    }
}
