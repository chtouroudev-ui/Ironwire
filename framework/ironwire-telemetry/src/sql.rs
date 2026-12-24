//! Statements as spans and in metrics, from what SQLx says to the log about each.
//!
//! It says it at the end of a statement, whoever began it: SQLx, SeaORM or a transaction. It does
//! not say whether there was an error.

use ironwire_web::measure;
use opentelemetry::trace::{Span as _, SpanKind, TraceContextExt, Tracer, TracerProvider};
use opentelemetry::{Context, KeyValue};
use opentelemetry_sdk::trace::{SdkTracer, SdkTracerProvider};
use std::fmt::Debug;
use std::time::{Duration, SystemTime};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{self, Layer};

/// Where SQLx says it.
pub(crate) const TARGET: &str = "sqlx::query";
/// More of a statement than this is left out.
const LONGEST: usize = 2000;

pub(crate) struct Statements(SdkTracer);

impl Statements {
    pub fn new(traces: &SdkTracerProvider) -> Statements {
        Statements(traces.tracer("ironwire"))
    }
}

#[derive(Default)]
struct Said {
    summary: String,
    statement: String,
    seconds: Option<f64>,
}

impl Visit for Said {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "summary" => self.summary = value.to_string(),
            "db.statement" => self.statement = value.trim().to_string(),
            _ => {}
        }
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        if field.name() == "elapsed_secs" {
            self.seconds = Some(value);
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn Debug) {}
}

impl<S: Subscriber> Layer<S> for Statements {
    fn on_event(&self, event: &Event<'_>, _: layer::Context<'_, S>) {
        if event.metadata().target() != TARGET {
            return;
        }
        let mut said = Said::default();
        event.record(&mut said);
        let Some(seconds) = said.seconds.filter(|it| it.is_finite() && *it >= 0.0) else { return };
        // A short statement is only in the summary.
        let statement = if said.statement.is_empty() { &said.summary } else { &said.statement };
        let operation = operation(statement);
        let system = measure::database();
        let mut labels = vec![("db.operation.name", operation)];
        labels.extend(system.map(|it| ("db.system.name", it)));
        measure::time(&measure::DB_TIME, &labels, Duration::from_secs_f64(seconds));

        // Not those that belong to no request, such as the look into the outbox each second.
        let context = Context::current();
        if !context.span().span_context().is_valid() {
            return;
        }
        let end = SystemTime::now();
        let span = self.0.span_builder(operation).with_kind(SpanKind::Client);
        let mut attributes = vec![
            KeyValue::new("db.operation.name", operation),
            KeyValue::new("db.query.text", without_values(statement, system == Some("postgresql"))),
        ];
        attributes.extend(system.map(|it| KeyValue::new("db.system.name", it)));
        let span = span.with_start_time(end - Duration::from_secs_f64(seconds)).with_attributes(attributes);
        span.start_with_context(&self.0, &context).end_with_timestamp(end);
    }
}

/// The first word, if it is one that SQL has.
fn operation(statement: &str) -> &'static str {
    let known = [
        "SELECT", "INSERT", "UPDATE", "DELETE", "WITH", "MERGE", "VALUES", "BEGIN", "COMMIT", "ROLLBACK", "SAVEPOINT",
        "RELEASE", "CREATE", "ALTER", "DROP", "SET", "COPY", "LOCK", "TRUNCATE", "PRAGMA", "NOTIFY", "LISTEN",
    ];
    let statement = statement.trim_start_matches(|it: char| it.is_whitespace() || it == '(');
    let word = statement.split(|it: char| !it.is_ascii_alphabetic()).next().unwrap_or_default();
    known.into_iter().find(|it| word.eq_ignore_ascii_case(it)).unwrap_or("_OTHER")
}

/// The statement with a `?` for each value that is written in it, and without its comments. A value
/// of `bind` was never there: `$1` is.
///
/// If it cannot tell where a text ends, all that follows is left out. In SQLite, `[` begins a name.
fn without_values(sql: &str, is_postgres: bool) -> String {
    let mut out = String::new();
    let mut rest = sql;
    // `E'a'` can go on after a space, with the same rules: `E'a' 'b'`, with a new line between them.
    let mut was_escaped = false;
    while let Some(next) = rest.chars().next() {
        if out.len() >= LONGEST {
            out.push_str(" ...");
            break;
        }
        // What a word or a number would go on from.
        let is_in_word = out.ends_with(|it: char| it.is_alphanumeric() || it == '_' || it == '$');
        let length = if next == '\'' {
            // `E'...'` has `\'`, and others have not, such as that of `LIKE'...'`.
            let before = out.strip_suffix(['e', 'E']);
            let is_escaped = before.is_some_and(|it| !it.ends_with(|it: char| it.is_alphanumeric() || it == '_'));
            was_escaped = is_escaped || (was_escaped && out.trim_end().ends_with('?'));
            let length = end_of_text(rest, was_escaped);
            out.push('?');
            length
        } else if next == '"' || next == '`' || (next == '[' && !is_postgres) {
            // A name, not a value, in PostgreSQL. In SQLite `"a"` can be a text, if there is no such name.
            let end = if next == '[' { ']' } else { next };
            let length = rest[1..].find(end).map(|it| it + 2);
            out.push_str(length.map_or("?", |it| &rest[..it]));
            length
        } else if rest.starts_with("--") || rest.starts_with("/*") {
            // It parts words, as a space does.
            if !out.ends_with(' ') && !out.is_empty() {
                out.push(' ');
            }
            if next == '-' { Some(rest.find('\n').unwrap_or(rest.len())) } else { end_of_comment(rest) }
        } else if next == '$' && !is_in_word && let Some(length) = end_of_dollars(rest) {
            out.push('?');
            length
        } else if next.is_ascii_digit() && !is_in_word {
            out.push('?');
            let is_number = |it: char| it.is_ascii_alphanumeric() || it == '.' || it == '_';
            Some(rest.find(|it| !is_number(it)).unwrap_or(rest.len()))
        } else if next.is_whitespace() {
            if !out.ends_with(' ') && !out.is_empty() {
                out.push(' ');
            }
            Some(next.len_utf8())
        } else {
            out.push(next);
            Some(next.len_utf8())
        };
        let Some(length) = length else {
            out.push_str(" ...");
            break;
        };
        rest = &rest[length..];
    }
    out
}

/// None if it has no end, or if that depends on `standard_conforming_strings`, which can be off.
fn end_of_text(text: &str, is_escaped: bool) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut at = 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' if is_escaped => at += 2,
            b'\'' if !is_escaped && bytes[at - 1] == b'\\' && at > 1 => return None,
            b'\'' if bytes.get(at + 1) == Some(&b'\'') => at += 2,
            b'\'' => return Some(at + 1),
            _ => at += 1,
        }
    }
    None
}

/// Comments of SQL can be in each other.
fn end_of_comment(text: &str) -> Option<usize> {
    let (mut at, mut depth) = (0, 0);
    while at < text.len() {
        let rest = &text.as_bytes()[at..];
        if rest.starts_with(b"/*") {
            depth += 1;
            at += 2;
        } else if rest.starts_with(b"*/") {
            depth -= 1;
            at += 2;
            if depth == 0 {
                return Some(at);
            }
        } else {
            at += 1;
        }
    }
    None
}

/// The end of `$$...$$` or `$tag$...$tag$`. None if it is none, and `Some(None)` if it has no end.
fn end_of_dollars(text: &str) -> Option<Option<usize>> {
    let tag = text[1..].find('$').map(|it| &text[..it + 2])?;
    let name = &tag[1..tag.len() - 1];
    if name.starts_with(|it: char| it.is_ascii_digit()) || !name.chars().all(|it| it.is_alphanumeric() || it == '_') {
        return None;
    }
    Some(text[tag.len()..].find(tag).map(|it| it + 2 * tag.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_value_is_left() {
        for (sql, expected) in [
            ("SELECT name FROM items\n    WHERE id = $1", "SELECT name FROM items WHERE id = $1"),
            ("SELECT * FROM t2 WHERE a = 'secret' AND b=12.5e3", "SELECT * FROM t2 WHERE a = ? AND b=?"),
            ("SELECT 'it''s secret', x", "SELECT ?, x"),
            (r"SELECT E'it\'s secret', x", "SELECT E?, x"),
            ("SELECT E'a'\n -- x\n 'it\\'s secret', 'b'", "SELECT E? ?, ?"),
            ("SELECT E'a', 'b' /* secret */ 'c'", "SELECT E?, ? ?"),
            // Without the E, it depends on a setting whether the text ends here.
            (r"SELECT * FROM a WHERE b LIKE'a\' AND c = 'secret'", "SELECT * FROM a WHERE b LIKE? ..."),
            (r"SELECT 'a\b', 'secret'", "SELECT ?, ?"),
            ("SELECT/**/4111111111111111, a/**/$$secret$$, b--\n12", "SELECT ?, a ?, b ?"),
            ("SELECT ARRAY['secret', $1], a[17]", "SELECT ARRAY[?, $1], a[?]"),
            ("SELECT 'secret", "SELECT ? ..."),
            ("SELECT $$secret 'a$$, $x$secret $$ $x$, $1", "SELECT ?, ?, $1"),
            ("SELECT $a$secret", "SELECT ? ..."),
            ("SELECT 1 -- secret\n, 2 /* secret /* secret */ secret */ FROM a", "SELECT ? , ? FROM a"),
            ("SELECT /* secret", "SELECT  ..."),
            (r#"SELECT "a 7" FROM "b""#, r#"SELECT "a 7" FROM "b""#),
            ("SELECT a1, _2, é3 FROM ünïcode WHERE x = 'é'", "SELECT a1, _2, é3 FROM ünïcode WHERE x = ?"),
            ("SELECT 0xSECRET, x'5EC2E7', -4", "SELECT ?, x?, -?"),
        ] {
            assert_eq!(without_values(sql, true), expected, "{sql}");
        }
        for (sql, expected) in [
            ("SELECT [it's], 'secret', 7", "SELECT [it's], ?, ?"),
            ("SELECT `it's`, 'secret'", "SELECT `it's`, ?"),
            ("SELECT [secret", "SELECT ? ..."),
        ] {
            assert_eq!(without_values(sql, false), expected, "{sql}");
        }
        let long = without_values(&"SELECT a, ".repeat(10_000), true);
        assert!(long.len() < LONGEST + 10 && long.ends_with(" ..."));
    }

    #[test]
    fn operations() {
        assert_eq!(operation("  (select 1)"), "SELECT");
        assert_eq!(operation("begin"), "BEGIN");
        assert_eq!(operation("secret"), "_OTHER");
        assert_eq!(operation(""), "_OTHER");
    }
}
