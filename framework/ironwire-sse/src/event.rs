//! One event, as the HTML standard writes it.

use bytes::Bytes;
use serde::Serialize;

/// What a page gets: `source.addEventListener("order", it => JSON.parse(it.data))`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    /// Whole lines, without the empty one that ends an event.
    lines: String,
    id: Option<u64>,
}

impl Event {
    /// An event with this name and text. A page gets each kind of line break as `\n`, and nothing at all if the
    /// text is empty: that is how browsers are.
    ///
    /// # Panics
    ///
    /// If the name is empty or has a line break. A page hears of `error` also when the connection is lost, so that
    /// is no good name.
    pub fn new(name: &'static str, text: impl AsRef<str>) -> Event {
        assert!(!name.is_empty() && !name.contains(['\r', '\n']), "{name:?} cannot be the name of an event");
        let text = text.as_ref();
        let mut lines = String::with_capacity(name.len() + text.len() + 32);
        lines.extend(["event: ", name, "\n"]);
        // Each of the three is the end of a line for a browser. What follows one could be a field of its own.
        for line in text.replace("\r\n", "\n").split(['\r', '\n']) {
            lines.extend(["data: ", line, "\n"]);
        }
        Event { lines, id: None }
    }

    /// An event with this name and value, in JSON.
    pub fn json(name: &'static str, value: &impl Serialize) -> Result<Event, serde_json::Error> {
        Ok(Event::new(name, serde_json::to_string(value)?))
    }

    /// For `EventStream::start`: a client that comes back says the last one that it has, and
    /// `EventStream::last_number` has it then. A `Feed` has numbers of its own.
    pub fn with_number(mut self, number: u64) -> Event {
        self.id = Some(number);
        self
    }

    pub(crate) fn into_lines(self) -> String {
        self.lines
    }

    pub(crate) fn into_bytes(self) -> Bytes {
        match self.id {
            Some(id) => with_id(self.lines, id),
            None => (self.lines + "\n").into(),
        }
    }
}

/// An event with its `id`, which must have no line break.
pub(crate) fn with_id(mut lines: String, id: impl std::fmt::Display) -> Bytes {
    use std::fmt::Write;
    // To a `String`, it cannot fail.
    let _ = write!(lines, "id: {id}\n\n");
    // Without the room that it has to grow, which could be as much again for as long as the event is kept.
    lines.into_bytes().into_boxed_slice().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_text_can_be_more_than_text() {
        let event = |text: &str| String::from_utf8(Event::new("a", text).into_bytes().to_vec()).unwrap();
        assert_eq!(event("one"), "event: a\ndata: one\n\n");
        assert_eq!(event(""), "event: a\ndata: \n\n");
        assert_eq!(
            event("1\n2\r3\r\n4\n\nid: 5"),
            "event: a\ndata: 1\ndata: 2\ndata: 3\ndata: 4\ndata: \ndata: id: 5\n\n"
        );
        assert_eq!(
            Event::json("a", &["x\ny"]).unwrap().with_number(7).into_bytes(),
            "event: a\ndata: [\"x\\ny\"]\nid: 7\n\n"
        );
    }

    #[test]
    #[should_panic(expected = "cannot be the name")]
    fn a_name_is_one_line() {
        Event::new("a\ndata: b", "");
    }
}
