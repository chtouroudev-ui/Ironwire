//! What a saga and its parts say to each other.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum What {
    Act(Value),
    Undo,
    /// It cannot be undone, but may not have been done yet. Then it never will be.
    Cancel,
    /// The saga is over, and asks nothing more.
    Forget,
}

/// To `saga.ask.<part>`.
#[derive(Serialize, Deserialize)]
pub(crate) struct Ask {
    /// The name of the saga, which the answer goes to.
    pub from: String,
    pub saga: String,
    pub step: i32,
    /// Whose step it is.
    pub part: String,
    pub what: What,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Said {
    Done(Value),
    Refused(String),
    Undone,
}

/// To `saga.answer.<saga>`.
#[derive(Serialize, Deserialize)]
pub(crate) struct Answer {
    pub saga: String,
    pub step: i32,
    /// Who says it.
    pub part: String,
    pub said: Said,
}

pub(crate) fn assert_name(name: &str) {
    let is_word = |it: u8| it.is_ascii_alphanumeric() || it == b'_' || it == b'-';
    let is_good = !name.is_empty() && name.len() <= 100 && name.bytes().all(is_word);
    assert!(is_good, "{name:?} is no name here: use at most 100 letters, digits, `_` and `-`");
}

/// Whether `Saga::start` can have made it. PostgreSQL cannot even be asked for some others.
pub(crate) fn is_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 100 && id.bytes().all(|it| it.is_ascii_alphanumeric())
}
