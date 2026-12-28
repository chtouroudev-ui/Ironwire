//! One entry, before it is written.

use ironwire_web::{AppError, RequestId, StatusCode};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Display;

/// The longest text in `changes`. Of a longer one, only its length and its hash are kept.
const MOST_TEXT: usize = 2048;
/// The longest `changes`.
pub(crate) const MOST: usize = 256 * 1024;
/// The longest of all other texts, in bytes. Three of them have to fit into a row of an index.
pub(crate) const MOST_NAME: usize = 512;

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
    /// What fields such as `name` had, also if that did not change: see `Hidden`.
    pub(crate) names: Vec<String>,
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
            names: Vec::new(),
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

    /// An entry that was cut would say something wrong, and a client can have chosen the item.
    pub(crate) fn check(&self) -> Result<(), AppError> {
        let all = [
            ("tenant", &self.tenant), ("issuer", &self.issuer), ("actor", &self.actor), ("via", &self.via),
            ("action", &self.action), ("kind", &self.kind), ("item", &self.item), ("request", &self.request),
        ];
        match all.iter().find(|it| it.1.len() > MOST_NAME) {
            Some((name, _)) => Err(AppError::new(StatusCode::UNPROCESSABLE_ENTITY)
                .with_detail(format!("The {name} is longer than {MOST_NAME} bytes, which the audit log cannot take."))),
            None => Ok(()),
        }
    }

    fn differ(mut self, mut before: Map<String, Value>, after: Map<String, Value>) -> Entry {
        self.names.extend(before.iter().chain(&after).flat_map(|(name, value)| names(name, value)).map(String::from));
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
    /// Each as its words.
    more: Vec<Vec<String>>,
    shown: Vec<String>,
}

/// Anywhere in a name.
const SECRETS: [&str; 18] = [
    "password", "passwd", "passphrase", "passcode", "secret", "token", "apikey", "accesskey", "privatekey", "signingkey",
    "encryptionkey", "authorization", "cookie", "credential", "sessionid", "recoverycode", "backupcode", "securitycode",
];
/// Only as a whole word: `pin` is in `shipping`, and `pass` in `passenger`.
const WORDS: [&str; 9] = ["pwd", "pass", "otp", "totp", "pin", "cvv", "cvc", "jwt", "bearer"];

/// Fields that say what the value beside them is, as in `{"name": "password", "value": "..."}`.
const NAMES: [&str; 6] = ["name", "key", "field", "header", "column", "property"];
const VALUES: [&str; 13] =
    ["value", "values", "val", "content", "data", "text", "from", "to", "old", "new", "before", "after", "default"];

/// `apiKey`, `api_key` and `API-Key` are all `apikey`.
fn plain(name: &str) -> String {
    name.chars().filter(|it| it.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// `ibanNumber`, `iban_number`, `IBANNumber` and `iban2` all begin with the word `iban`.
fn words(name: &str) -> Vec<String> {
    let letters: Vec<char> = name.chars().collect();
    let mut all = vec![String::new()];
    for (at, it) in letters.iter().enumerate() {
        let before = at.checked_sub(1).map(|it| letters[it]);
        let after = letters.get(at + 1);
        let is_new = before.is_some_and(|before| {
            (it.is_uppercase() && (!before.is_uppercase() || after.is_some_and(|it| it.is_lowercase())))
                || it.is_numeric() != before.is_numeric()
        });
        if is_new || !it.is_alphanumeric() {
            all.push(String::new());
        }
        if it.is_alphanumeric() {
            all.last_mut().expect("there is always one").extend(it.to_lowercase());
        }
    }
    all.retain(|it| !it.is_empty());
    all
}

/// The texts of a field that names another one, also if it was changed.
fn names<'a>(field: &str, value: &'a Value) -> Vec<&'a str> {
    if !NAMES.contains(&&*plain(field)) {
        return Vec::new();
    }
    match value {
        Value::String(it) => vec![it],
        Value::Object(all) if is_change(all) => all.values().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn is_change(all: &Map<String, Value>) -> bool {
    all.keys().all(|it| it == "from" || it == "to")
}

impl Hidden {
    pub fn hide(&mut self, field: &str) {
        self.more.extend(Some(words(field)).filter(|it| !it.is_empty()));
    }

    pub fn show(&mut self, field: &str) {
        self.shown.push(plain(field));
    }

    fn has(&self, name: &str) -> bool {
        let (plain, words) = (plain(name), words(name));
        if self.shown.contains(&plain) {
            return false;
        }
        SECRETS.iter().any(|it| plain.contains(it))
            || words.iter().any(|it| WORDS.contains(&&**it))
            || self.more.iter().any(|it| it.concat() == plain || words.windows(it.len()).any(|some| some == it))
    }

    /// Takes out what is hidden, however deep, and shortens what is long. That a hidden field has changed is
    /// still to be seen. `known` are texts of `NAMES` that `changes` may not have.
    pub fn clean(&self, changes: &mut Map<String, Value>, known: &[String]) {
        let is_named = known.iter().any(|it| self.has(it))
            || changes.iter().flat_map(|(name, value)| names(name, value)).any(|it| self.has(it));
        for (name, value) in changes {
            if self.has(name) || (is_named && VALUES.contains(&&*plain(name))) {
                hide(value);
            } else {
                self.clean_value(value);
            }
        }
    }

    fn clean_value(&self, value: &mut Value) {
        match value {
            Value::Object(all) => self.clean(all, &[]),
            // A header or a field, as in `["authorization", "..."]`.
            Value::Array(all) if matches!(&all[..], [Value::String(name), _] if self.has(name)) => hide(&mut all[1]),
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
        Value::Object(all) if is_change(all) => all.values_mut().for_each(cover),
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
        hidden.clean(&mut changes, &entry.names);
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
        let mut hidden = Hidden::default();
        hidden.hide("iban");
        hidden.show("token_count");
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
    fn names_of_secrets() {
        let mut hidden = Hidden::default();
        for name in ["iban", "home-address", ""] {
            hidden.hide(name);
        }
        hidden.show("pinCount");
        for name in [
            "pwd", "user_pwd", "pass", "dbPass", "otp", "otpCode", "pin", "PIN2", "cvv", "accessKey", "signing_key", "encryptionKey",
            "jwt", "recovery_codes", "pass word", "iban", "IBAN", "Iban", "iban_number", "customerIBANNumber", "ibans2iban",
            "homeAddress", "old_home_address", "homeaddress", "passwordHash",
        ] {
            assert!(hidden.has(name), "{name}");
        }
        for name in [
            "shipping", "passenger", "compass", "option", "spinning", "ibanlike", "address", "home", "pin_count", "monkey", "key", "", "_",
        ] {
            assert!(!hidden.has(name), "{name}");
        }
    }

    #[test]
    fn secrets_beside_their_name() {
        let is = |changes: Entry| cleaned(changes, &Hidden::default());
        let all = json!([{ "name": "password", "value": "s", "id": 7 }, { "name": "color", "value": "red" }]);
        let changes = is(entry().with("fields", all).unwrap());
        assert_eq!(changes["fields"], json!([{ "name": "password", "value": "(hidden)", "id": 7 }, { "name": "color", "value": "red" }]));
        let headers = json!([["authorization", "s"], ["accept", "x"], ["cookie", ["s"]]]);
        let changes = is(entry().with("headers", headers).unwrap());
        assert_eq!(changes["headers"], json!([["authorization", "(hidden)"], ["accept", "x"], ["cookie", "(hidden)"]]));
        // A row of a table of settings, whose name does not change, and so is not in the entry.
        let row = |name: &str, value: &str| json!({ "key": name, "value": value });
        let changes = is(entry().changed(&row("smtp_password", "s"), &row("smtp_password", "t")).unwrap());
        assert_eq!(changes, json!({ "value": { "from": "(hidden)", "to": "(hidden)" } }));
        let changes = is(entry().changed(&row("api_token", "s"), &row("color", "red")).unwrap());
        assert_eq!(changes["value"], json!({ "from": "(hidden)", "to": "(hidden)" }));
        let changes = is(entry().created(&row("api_token", "s")).unwrap());
        assert_eq!(changes, json!({ "key": { "to": "api_token" }, "value": { "to": "(hidden)" } }));
        let changes = is(entry().changed(&row("color", "blue"), &row("color", "red")).unwrap());
        assert_eq!(changes, json!({ "value": { "from": "blue", "to": "red" } }));
    }

    #[test]
    fn names_that_are_too_long() {
        let long = "é".repeat(MOST_NAME / 2);
        assert!(Entry::by_id(&long, &long, &long).on(&long, &long).via(&long).tenant(&long).check().is_ok());
        let error = entry().on("note", long + "x").check().unwrap_err();
        assert_eq!(error.status(), 422);
        assert!(error.detail().unwrap().contains("The item is longer than 512 bytes"), "{error:?}");
    }

    #[test]
    fn long_texts() {
        let (short, long) = ("x".repeat(MOST_TEXT), "x".repeat(MOST_TEXT + 1));
        let changes = cleaned(entry().with("a", &short).unwrap().with("b", [&long]).unwrap(), &Hidden::default());
        assert_eq!(changes["a"], *short);
        assert!(changes["b"][0].as_str().unwrap().starts_with("(2049 bytes, SHA-256 "));
    }
}
