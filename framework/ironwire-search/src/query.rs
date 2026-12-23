//! What to look for.

use serde::Serialize;
use serde_json::{Value, json};

/// Which documents. All conditions have to hold, and none are met by all documents.
///
/// ```
/// use ironwire_search::Query;
/// let query = Query::words(&["title^3", "text"], "green tea").eq("kind", "book").gte("price", 10);
/// ```
///
/// A field is a name in the program; `^3` counts it three times as much. What a client sent
/// is only ever words to look for or a value to compare with: `*`, `AND` or `{"script": …}`
/// in it mean nothing. `Search::client` has all that the server can do.
#[derive(Clone, Debug, Default)]
pub struct Query {
    words: Vec<Value>,
    conditions: Vec<Value>,
    not: Vec<Value>,
}

impl Query {
    /// All documents, until there are conditions.
    pub fn new() -> Query {
        Query::default()
    }

    /// All of these words, each in one of these fields, written with a mistake or not. The
    /// documents that fit best come first. No words are met by no document.
    pub fn words(fields: &[&'static str], words: &str) -> Query {
        Query::new().and_words(fields, words)
    }

    /// As `words`, for what is typed at this moment: the last word can be the beginning of one.
    pub fn typed(fields: &[&'static str], words: &str) -> Query {
        let mut query = Query::new();
        // No mistakes here: the server knows none in the last word.
        query.words.push(json!({ "multi_match": {
            "query": words, "fields": fields, "type": "bool_prefix", "operator": "and" } }));
        query
    }

    /// These words too, in these fields.
    pub fn and_words(mut self, fields: &[&'static str], words: &str) -> Query {
        self.words.push(json!({ "multi_match": {
            "query": words, "fields": fields, "type": "best_fields", "operator": "and",
            // How many mistakes a word can have depends on its length, and its first letter
            // has to be right, or a server has to compare it with far too many.
            "fuzziness": "AUTO", "prefix_length": 1, "max_expansions": 50 } }));
        self
    }

    /// The field has exactly this value, or is a list that has it. For a text, the field has
    /// to be a `keyword` in the index.
    pub fn eq(mut self, field: &'static str, value: impl Serialize) -> Query {
        self.conditions.push(term(field, &value));
        self
    }

    /// The field does not have this value; it may be missing.
    pub fn ne(mut self, field: &'static str, value: impl Serialize) -> Query {
        self.not.push(term(field, &value));
        self
    }

    /// The field has one of these values. No values are met by no document.
    pub fn any_of<V: Serialize>(mut self, field: &'static str, values: impl IntoIterator<Item = V>) -> Query {
        let values: Vec<Value> = values.into_iter().map(|it| plain(&it)).collect();
        self.conditions.push(json!({ "terms": { field: values } }));
        self
    }

    pub fn gt(self, field: &'static str, value: impl Serialize) -> Query {
        self.range(field, "gt", &value)
    }

    pub fn gte(self, field: &'static str, value: impl Serialize) -> Query {
        self.range(field, "gte", &value)
    }

    pub fn lt(self, field: &'static str, value: impl Serialize) -> Query {
        self.range(field, "lt", &value)
    }

    pub fn lte(self, field: &'static str, value: impl Serialize) -> Query {
        self.range(field, "lte", &value)
    }

    fn range(mut self, field: &'static str, side: &str, value: &impl Serialize) -> Query {
        self.conditions.push(json!({ "range": { field: { side: plain(value) } } }));
        self
    }

    pub(crate) fn into_value(self) -> Value {
        json!({ "bool": { "must": self.words, "filter": self.conditions, "must_not": self.not } })
    }
}

/// A list or an object is no value to compare with, and could be read as something else by
/// the server. As its text, it is one, and finds nothing.
fn plain(value: &impl Serialize) -> Value {
    match serde_json::to_value(value) {
        Ok(it @ (Value::Bool(_) | Value::Number(_) | Value::String(_))) => it,
        Ok(it) => Value::String(it.to_string()),
        Err(_) => Value::String(String::new()),
    }
}

fn term(field: &'static str, value: &impl Serialize) -> Value {
    json!({ "term": { field: { "value": plain(value) } } })
}

/// Which of the documents that were found, and in what order: the best first, unless there
/// is a `sort_by`.
#[derive(Clone, Debug)]
pub struct Page {
    pub(crate) limit: u32,
    pub(crate) skip: u32,
    pub(crate) sort: Vec<Value>,
}

impl Page {
    /// The first `limit` of them. There is no default: they all go to memory.
    pub fn of(limit: u32) -> Page {
        Page { limit, skip: 0, sort: Vec::new() }
    }

    /// Leaves out the first ones. The server refuses more than 10,000 with the limit, which
    /// is an error here: check a number that a client sent.
    pub fn skip(mut self, skip: u32) -> Page {
        self.skip = skip;
        self
    }

    /// By a field that is a number, a date, a boolean or a `keyword`. Those without it come
    /// last.
    pub fn sort_by(mut self, field: &'static str) -> Page {
        self.sort.push(json!({ field: { "order": "asc" } }));
        self
    }

    pub fn sort_by_descending(mut self, field: &'static str) -> Page {
        self.sort.push(json!({ field: { "order": "desc" } }));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_values() {
        let object = json!({ "script": "x" });
        let query = Query::words(&["a"], "b AND *").eq("c", &object).gt("d", [1]).any_of("e", [json!([2])]);
        let value = query.ne("f", 1).into_value();
        let all = &value["bool"];
        assert_eq!(all["must"][0]["multi_match"]["query"], "b AND *");
        assert_eq!(all["filter"][0]["term"]["c"]["value"], r#"{"script":"x"}"#);
        assert_eq!(all["filter"][1]["range"]["d"]["gt"], "[1]");
        assert_eq!(all["filter"][2]["terms"]["e"][0], "[2]");
        assert_eq!(all["must_not"][0]["term"]["f"]["value"], 1);
    }
}
