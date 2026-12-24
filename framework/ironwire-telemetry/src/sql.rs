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
            KeyValue::new("db.query.text", without_values(statement)),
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
/// Nobody says whether the statement was for PostgreSQL or for SQLite, and a program can have both. So
/// it is read by the rules of each, and what follows the first difference is left out, as is what
/// follows a text whose end is not certain. **It can leave out too much.** In SQLite, `"a"` is a text
/// if there is no such name, and that is not seen.
fn without_values(sql: &str) -> String {
    let (one, other) = (masked(sql, Rules::Postgres), masked(sql, Rules::Sqlite));
    if one == other {
        return one;
    }
    let same: usize = one.chars().zip(other.chars()).take_while(|it| it.0 == it.1).map(|it| it.0.len_utf8()).sum();
    format!("{} ...", one[..same].trim_end())
}

#[derive(Clone, Copy, PartialEq)]
enum Rules {
    Postgres,
    Sqlite,
}

/// Part of a word, but not the first of it: both take all that is not ASCII, also a space.
fn is_in_word(it: char) -> bool {
    it.is_ascii_alphanumeric() || matches!(it, '_' | '$') || !it.is_ascii()
}

fn is_space(it: char) -> bool {
    matches!(it, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// How far `rest` goes on with what `is_part` says.
fn length(rest: &str, is_part: impl Fn(char) -> bool) -> usize {
    rest.find(|it| !is_part(it)).unwrap_or(rest.len())
}

fn masked(sql: &str, rules: Rules) -> String {
    let is_postgres = rules == Rules::Postgres;
    let mut out = String::new();
    let mut rest = sql;
    while let Some(next) = rest.chars().next() {
        if out.len() > LONGEST {
            break;
        }
        let length = if next == '\'' {
            out.push('?');
            end_of_text(rest)
        } else if is_space(next) || rest.starts_with("--") || rest.starts_with("/*") {
            // A comment parts words, as a space does.
            if !out.ends_with(' ') && !out.is_empty() {
                out.push(' ');
            }
            match next {
                '-' if is_postgres => Some(length(rest, |it| it != '\n' && it != '\r')),
                '-' => Some(length(rest, |it| it != '\n')),
                '/' => end_of_comment(rest, is_postgres),
                _ => Some(length(rest, is_space)),
            }
        } else if next == '"' || (!is_postgres && matches!(next, '`' | '[')) {
            let end = if next == '[' { ']' } else { next };
            let name = rest[1..].find(end).map(|it| &rest[..it + 2]);
            // A name. In brackets it is also an array of PostgreSQL, whose numbers are values.
            let is_simple = name.is_some_and(|it| !it.contains(['\'', '"', '`', '$', '-', '/']));
            if next == '[' && is_simple {
                out.push('[');
                Some(1)
            } else {
                out.push_str(name.unwrap_or("?"));
                name.map(str::len)
            }
        } else if next == '$' && is_postgres && let Some(length) = end_of_dollars(rest) {
            out.push('?');
            length
        } else if next.is_ascii_digit() {
            out.push('?');
            Some(length(rest, |it| it.is_ascii_alphanumeric() || matches!(it, '.' | '_')))
        } else if matches!(next, '$' | '@' | '#' | ':') && !is_postgres {
            // `$1`, `$name`, `:name`. `$name(...)` is one name up to the `)`, whatever is in it.
            let end = 1 + length(&rest[1..], is_in_word);
            out.push_str(&rest[..end]);
            let more = &rest[end..];
            let inside = &more[..length(more, |it| it != ')' && !is_space(it))];
            let is_name = end > 1 && inside.starts_with('(');
            (!is_name || !inside.contains(['\'', '"', '`', '[', '-', '/', '$'])).then_some(end)
        } else if next == '$' {
            // PostgreSQL ends it at the last digit.
            let end = 1 + length(&rest[1..], |it| it.is_ascii_digit());
            out.push_str(&rest[..end]);
            Some(end)
        } else if is_in_word(next) {
            let end = length(rest, is_in_word);
            out.push_str(&rest[..end]);
            Some(end)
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
    if out.len() > LONGEST {
        out.truncate(out.floor_char_boundary(LONGEST));
        out.push_str(" ...");
    }
    out
}

/// None if it has no end, or if a `\` is before a `'`: then the end depends on whether it is `E'...'`, or
/// goes on from one, and on `standard_conforming_strings`, which can be off.
fn end_of_text(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut at = 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\'' if bytes[at - 1] == b'\\' => return None,
            b'\'' if bytes.get(at + 1) == Some(&b'\'') => at += 2,
            b'\'' => return Some(at + 1),
            _ => at += 1,
        }
    }
    None
}

/// Comments of PostgreSQL can be in each other.
fn end_of_comment(text: &str, are_nested: bool) -> Option<usize> {
    let (mut at, mut depth) = (2, 1);
    while at < text.len() {
        let rest = &text.as_bytes()[at..];
        if rest.starts_with(b"/*") && are_nested {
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
    if name.starts_with(|it: char| it.is_ascii_digit()) || !name.chars().all(is_in_word) {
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
            ("SELECT 'secret", "SELECT ? ..."),
            ("SELECT E'a', 'b' /* secret */ 'c'", "SELECT E?, ? ?"),
            // It depends on much whether these end here.
            (r"SELECT E'it\'s secret', x", "SELECT E? ..."),
            ("SELECT E'a'\n -- x\n 'it\\'s secret', 'b'", "SELECT E? ? ..."),
            (r"SELECT E'a', b ? 'c\', 'secret'", "SELECT E?, b ? ? ..."),
            (r"SELECT E'a' 'b\', 'secret'", "SELECT E? ? ..."),
            (r"SELECT * FROM a WHERE b LIKE'a\' AND c = 'secret'", "SELECT * FROM a WHERE b LIKE? ..."),
            (r"SELECT 'a\b', 'secret'", "SELECT ?, ?"),
            ("SELECT/**/4111111111111111, a--\n12", "SELECT ?, a ?"),
            ("SELECT 1 -- secret\n, 2 /* secret */ FROM a", "SELECT ? , ? FROM a"),
            ("SELECT /* secret", "SELECT  ..."),
            (r#"SELECT "a 7" FROM "b""#, r#"SELECT "a 7" FROM "b""#),
            ("SELECT a1, _2, é3 FROM ünïcode WHERE x = 'é'", "SELECT a1, _2, é3 FROM ünïcode WHERE x = ?"),
            ("SELECT 0xSECRET, x'5EC2E7', -4", "SELECT ?, x?, -?"),
            ("SELECT a::varchar(20), :name, @name, ?1", "SELECT a::varchar(?), :name, @name, ??"),
            ("SELECT ARRAY[$1, 17], a[17], [a b]", "SELECT ARRAY[$1, ..."),
            ("SELECT ARRAY[12, a], a[17], [a b]", "SELECT ARRAY[?, a], a[?], [a b]"),
            // From here on, PostgreSQL and SQLite do not agree.
            ("SELECT ARRAY['secret', $1], a[17]", "SELECT ARRAY[ ..."),
            ("SELECT [it's], 'secret', 7", "SELECT [it ..."),
            ("SELECT `it's`, 'secret'", "SELECT `it ..."),
            ("SELECT [secret", "SELECT ..."),
            ("SELECT a, $$secret$$", "SELECT a, ..."),
            ("SELECT $a$secret", "SELECT ..."),
            ("SELECT 1 /* a /* b */ secret */ FROM a", "SELECT ? ..."),
            ("SELECT 1 -- a\r, 'secret'", "SELECT ? ..."),
            ("SELECT $a('), 'secret'", "SELECT $a ..."),
        ] {
            assert_eq!(without_values(sql), expected, "{sql}");
        }
        for long in ["SELECT a, ".repeat(10_000), "é".repeat(10_000), format!("\"{}\"", "é".repeat(10_000))] {
            let long = without_values(&long);
            assert!(long.len() < LONGEST + 10 && long.ends_with(" ..."), "{}", long.len());
        }
    }

    /// Numbers that look random and are the same each time.
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, end: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 20) as usize % end
        }

        fn one<'a>(&mut self, of: &[&'a str]) -> &'a str {
            of[self.below(of.len())]
        }

        /// What can confuse a reader, and is not what ends it.
        fn junk(&mut self, not: &[&str]) -> String {
            let all = [
                "'", "''", "\"", "`", "[", "]", "$$", "$a$", "$", "\\", "--", "/*", "*/", "\n", "\r", " ", "E", "é", "(", ")", ":a", "1",
                ",", "?",
            ];
            let mut junk: String = (0..self.below(4)).map(|_| self.one(&all)).collect();
            while let Some(it) = not.iter().find(|it| junk.contains(**it)) {
                junk = junk.replace(it, "");
            }
            junk
        }

        /// A part of a statement that is one thing by the rules, with a secret in it if it is a value.
        fn part(&mut self, rules: Rules) -> String {
            let secret = "Secret";
            let (before, after) = (self.junk(&[]), self.junk(&[]));
            let is_postgres = rules == Rules::Postgres;
            match self.below(13) {
                0..3 => format!("'{}{secret}{}'", before.replace('\'', "''"), after.replace('\'', "''")),
                3 => format!("4{secret}"),
                4 => format!("--{}{secret}\n", self.junk(&["\n", "\r"])),
                // A `/` or a `*` at an end would be part of what is around it.
                5 => format!("/*{} {secret} {}*/", self.junk(&["/", "*"]), self.junk(&["/", "*"])),
                6 => format!("\"{}\"", before.replace('"', "\"\"")),
                7 if is_postgres => {
                    let text = |it: String| it.replace('\\', "\\\\").replace('\'', "\\'");
                    format!("{}'{}{secret}{}'", self.one(&["E", "e"]), text(before), text(after))
                }
                8 if is_postgres => {
                    let tag = self.one(&["$$", "$b$", "$é$"]);
                    // A `$` at the end would be part of the tag.
                    format!("{tag}{}{secret}{}{tag}", self.junk(&["$"]), self.junk(&["$"]))
                }
                9 if is_postgres => format!("/*{0} /* {secret} */ {secret} {0}*/", self.junk(&["/", "*"])),
                7 => format!("[{}]", self.junk(&["]"])),
                8 => format!("`{}`", before.replace('`', "``")),
                9 => format!("$a({})", self.junk(&[")", "\n", "\r", " "])),
                10 => format!("{}{}", self.one(&["$", "a$"]), self.below(20)),
                _ => self.one(&["SELECT", "LIKE", "E", "a$E", "?", "?|", "[", "]", "(", ")", ",", "->>", "::", "=", "é", "é E"]).to_string(),
            }
        }
    }

    /// Statements of random parts, each known to be a value, a comment or neither.
    #[test]
    fn no_secret_comes_out() {
        let (mut dice, mut are_whole) = (Dice(0x2545_F491_4F6C_DD1D), 0);
        for _ in 0..300_000 {
            for rules in [Rules::Postgres, Rules::Sqlite] {
                let mut sql = String::new();
                for _ in 0..dice.below(9) + 1 {
                    let part = dice.part(rules);
                    // In SQLite, `[` alone begins a name.
                    if rules == Rules::Postgres || part != "[" {
                        sql.push_str(&part);
                        sql.push_str(dice.one(&[" ", " ", "\n", ", ", "\t"]));
                    }
                }
                let said = without_values(&sql);
                assert!(!said.contains("Secret"), "{sql:?} is {said:?}");
                are_whole += usize::from(!said.ends_with(" ..."));
            }
        }
        // Not because it leaves out everything.
        assert!(are_whole > 100_000, "{are_whole}");
    }

    #[test]
    fn operations() {
        assert_eq!(operation("  (select 1)"), "SELECT");
        assert_eq!(operation("begin"), "BEGIN");
        assert_eq!(operation("secret"), "_OTHER");
        assert_eq!(operation(""), "_OTHER");
    }
}
