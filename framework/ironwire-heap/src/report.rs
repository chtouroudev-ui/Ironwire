//! A profile for people, and for tools.

use crate::dump::Stack;
use std::collections::HashMap;
use std::fmt::Write;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

/// How many are in a list, and how many calls each has.
const MOST: usize = 15;
const DEEPEST: usize = 8;

/// When it was made, and what each chain of calls held.
type Report = (Instant, HashMap<Vec<usize>, Stack>);
/// The last one, to compare with.
static LAST: Mutex<Option<Report>> = Mutex::new(None);

pub(crate) fn text(stacks: Vec<Stack>) -> String {
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    let total: f64 = stacks.iter().map(|it| it.bytes).sum();
    let now: HashMap<Vec<usize>, Stack> = stacks.into_iter().map(|it| (it.calls.clone(), it)).collect();
    let mut names = Names::default();
    let mut out = format!("Held by Rust code: {}, from a sample.\n", size(total));

    if let Some((when, before)) = &*last {
        let seconds = when.elapsed().as_secs();
        let old: f64 = before.values().map(|it| it.bytes).sum();
        let _ = writeln!(
            out,
            "{} {} since the last profile, {} min {} s ago.",
            size((total - old).abs()),
            if total >= old { "more" } else { "less" },
            seconds / 60,
            seconds % 60
        );
        let grown = now.iter().map(|(calls, it)| {
            let old = before.get(calls);
            let (bytes, count) = old.map_or((0.0, 0.0), |it| (it.bytes, it.count));
            Stack { calls: calls.clone(), bytes: it.bytes - bytes, count: it.count - count }
        });
        let grown = grown.filter(|it| it.bytes > 0.0).collect();
        out.push_str("\n== What has grown since ==\n");
        list(&mut out, grown, &mut names);
    } else {
        out.push_str("Ask again later to see what has grown since now.\n");
    }
    out.push_str("\n== What holds the most ==\n");
    list(&mut out, now.values().cloned().collect(), &mut names);
    *last = Some((Instant::now(), now));
    out
}

fn list(out: &mut String, stacks: Vec<Stack>, names: &mut Names) {
    // The same functions can be there with other lines in them.
    let mut same: HashMap<Vec<String>, (f64, f64)> = HashMap::new();
    let mut stacks = stacks;
    stacks.sort_by(|a, b| b.bytes.total_cmp(&a.bytes));
    // Names take a while, and what is small is chance.
    for stack in stacks.iter().take(20 * MOST) {
        let sum = same.entry(names.of(&stack.calls)).or_default();
        sum.0 += stack.bytes;
        sum.1 += stack.count;
    }
    let mut same: Vec<_> = same.into_iter().collect();
    same.sort_by(|a, b| b.1.0.total_cmp(&a.1.0));
    if same.is_empty() {
        out.push_str("nothing\n");
    }
    for (calls, (bytes, count)) in same.into_iter().take(MOST) {
        let _ = writeln!(out, "\n{} in about {count:.0} pieces", size(bytes));
        for call in calls {
            let _ = writeln!(out, "    {call}");
        }
    }
}

fn size(bytes: f64) -> String {
    if bytes < 1048576.0 { format!("{:.0} KiB", bytes / 1024.0) } else { format!("{:.1} MiB", bytes / 1048576.0) }
}

#[derive(Default)]
struct Names(HashMap<usize, Vec<String>>);

impl Names {
    /// The functions that called for it, without those of the allocator and of the standard library. The
    /// nearest first.
    fn of(&mut self, calls: &[usize]) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for call in calls {
            for name in self.0.entry(*call).or_insert_with(|| resolve(*call)) {
                if !is_noise(name) && names.last() != Some(name) {
                    names.push(name.clone());
                }
                if names.len() == DEEPEST {
                    return names;
                }
            }
        }
        if names.is_empty() {
            names.push("(only the standard library)".into());
        }
        names
    }
}

/// What is there, and what is inlined there. An address without a name stays one.
fn resolve(call: usize) -> Vec<String> {
    let mut names = Vec::new();
    // It is where the call returns to, which can be in the next function.
    backtrace::resolve((call - 1) as *mut _, |symbol| {
        let Some(name) = symbol.name() else { return };
        // Without the hash at its end.
        names.push(place(format!("{name:#}"), symbol.filename()));
    });
    if names.is_empty() {
        names.push(format!("{call:#x}"));
    }
    names
}

/// With `debug = "line-tables-only"`, a function that was merged into another has its last name only: `reserve`.
/// Then this adds the file where it is.
fn place(name: String, file: Option<&Path>) -> String {
    let Some(file) = file.map(|it| it.to_string_lossy().replace('\\', "/")) else { return name };
    if file.contains("/jemalloc/") {
        return format!("_rjem_{name}");
    }
    // Generic arguments and the numbers of closures have their whole names.
    let own = name.split(['<', '{']).next().unwrap_or_default();
    if own.contains("::") || name.starts_with('<') || name.contains("::{") {
        return name;
    }
    if file.starts_with("/rustc/") || file.contains("/rustlib/src/") {
        return format!("std::{name}");
    }
    let parts: Vec<&str> = file.split('/').collect();
    let begin = parts.iter().rposition(|it| *it == "src").unwrap_or(parts.len().saturating_sub(2));
    format!("{name} in {}", parts[begin.saturating_sub(1)..].join("/"))
}

fn is_noise(name: &str) -> bool {
    let start = name.trim_start_matches(['<', '&']);
    let start = start.strip_prefix("dyn ").unwrap_or(start);
    let of = ["alloc::", "core::", "std::", "hashbrown::", "tikv_jemallocator::", "_rjem_", "prof_", "imalloc", "__rust", "__rustc", "backtrace::"];
    of.iter().any(|it| start.starts_with(it)) || ["je_malloc", "malloc", "calloc", "realloc"].contains(&start)
}

/// For `go tool pprof`, Pyroscope and others.
pub(crate) fn pprof(stacks: Vec<Stack>) -> Vec<u8> {
    crate::pprof::encode(stacks.iter().map(|it| (&*it.calls, it.count, it.bytes)), resolve)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places() {
        for (name, file, expected) in [
            ("shop::buy", "/home/me/shop/src/main.rs", "shop::buy"),
            ("<shop::Cart as shop::Buy>::buy", "/home/me/shop/src/main.rs", "<shop::Cart as shop::Buy>::buy"),
            ("buy::{closure#0}", "/home/me/shop/src/main.rs", "buy::{closure#0}"),
            ("buy", "/home/me/shop/src/main.rs", "buy in shop/src/main.rs"),
            ("reserve", "C:\\r\\bytes-1.11.0\\src\\bytes_mut.rs", "reserve in bytes-1.11.0/src/bytes_mut.rs"),
            ("{async_fn#0}<a::B>", "/x/web/src/a/b.rs", "{async_fn#0}<a::B> in web/src/a/b.rs"),
            ("leaks", "ironwire-heap/tests/profile.rs", "leaks in ironwire-heap/tests/profile.rs"),
            ("main", "main.rs", "main in main.rs"),
            ("grow", "/rustc/0123/library/alloc/src/raw_vec/mod.rs", "std::grow"),
            ("do_rallocx", "/x/out/build/jemalloc/src/jemalloc.c", "_rjem_do_rallocx"),
        ] {
            assert_eq!(place(name.into(), Some(Path::new(file))), expected);
        }
        assert_eq!(place("main".into(), None), "main");
        assert!(is_noise("std::grow") && is_noise("_rjem_do_rallocx") && !is_noise("grow in shop/src/std::.rs"));
    }
}
