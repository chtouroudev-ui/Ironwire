//! What is refused before `async-graphql` looks at a query. Its own limits walk through a
//! fragment each time that it is used, so a short query could keep them busy for years:
//! `fragment a on Q { ...b ...b } fragment b on Q { ...c ...c }` and so on.

use async_graphql::Name;
use async_graphql::parser::types::{ExecutableDocument, Selection, SelectionSet};
use std::collections::HashMap;

/// How deep brackets can be in each other. The parser calls itself for each of them.
const DEEPEST: usize = 64;

/// Whether the brackets are in each other no deeper than the parser can bear. What is in
/// strings and comments does not count.
pub(crate) fn is_shallow(query: &str) -> bool {
    let mut depth = 0_usize;
    let mut rest = query.as_bytes();
    while let Some((first, more)) = rest.split_first() {
        rest = more;
        match first {
            b'{' | b'[' | b'(' => {
                depth += 1;
                if depth > DEEPEST {
                    return false;
                }
            }
            b'}' | b']' | b')' => depth = depth.saturating_sub(1),
            b'#' => {
                let end = rest.iter().position(|it| matches!(it, b'\n' | b'\r')).unwrap_or(rest.len());
                rest = &rest[end..];
            }
            b'"' => rest = after_string(rest),
            _ => {}
        }
    }
    true
}

/// What comes after a string of which the first quote is gone.
fn after_string(mut rest: &[u8]) -> &[u8] {
    let is_block = rest.starts_with(b"\"\"");
    if is_block {
        rest = &rest[2..];
    }
    loop {
        match rest {
            [] => return rest,
            [b'\\', b'"', b'"', b'"', more @ ..] if is_block => rest = more,
            [b'"', b'"', b'"', more @ ..] if is_block => return more,
            [b'\\', _, more @ ..] if !is_block => rest = more,
            [b'"', more @ ..] if !is_block => return more,
            // It ends with the line. The parser says what is wrong.
            [b'\n', ..] if !is_block => return rest,
            [_, more @ ..] => rest = more,
        }
    }
}

/// How much there is once each fragment stands where it is used.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Size {
    pub fields: usize,
    pub depth: usize,
}

/// The most operations and fragments of one document. `async-graphql` goes through all of
/// them, also if they are not used.
const MOST_OPERATIONS: usize = 20;
const MOST_FRAGMENTS: usize = 100;

pub(crate) fn has_too_many(document: &ExecutableDocument) -> bool {
    document.operations.iter().count() > MOST_OPERATIONS || document.fragments.len() > MOST_FRAGMENTS
}

/// The size of all operations and all fragments together, whether they are used or not, and
/// the largest depth. None if a fragment is in itself. Looks at each fragment once, however
/// often it is used.
pub(crate) fn size(document: &ExecutableDocument) -> Option<Size> {
    let mut known = HashMap::new();
    let operations = document.operations.iter().map(|it| &it.1.node.selection_set.node);
    let fragments = document.fragments.values().map(|it| &it.node.selection_set.node);
    let mut all = Size::default();
    for set in operations.chain(fragments) {
        let one = measure(document, set, &mut known)?;
        all = Size { fields: all.fields.saturating_add(one.fields), depth: all.depth.max(one.depth) };
    }
    Some(all)
}

/// `known` has none for a fragment that is being looked at.
fn measure<'a>(
    document: &'a ExecutableDocument,
    set: &'a SelectionSet,
    known: &mut HashMap<&'a Name, Option<Size>>,
) -> Option<Size> {
    let mut sum = Size::default();
    for selection in &set.items {
        let one = match &selection.node {
            Selection::Field(field) => {
                let inner = measure(document, &field.node.selection_set.node, known)?;
                Size { fields: inner.fields.saturating_add(1), depth: inner.depth + 1 }
            }
            Selection::InlineFragment(inline) => {
                let inner = measure(document, &inline.node.selection_set.node, known)?;
                Size { fields: inner.fields.saturating_add(1), depth: inner.depth + 1 }
            }
            Selection::FragmentSpread(spread) => {
                let name = &spread.node.fragment_name.node;
                match known.get(name) {
                    Some(size) => (*size)?,
                    None => {
                        // `async-graphql` says that it is not there.
                        let Some((name, fragment)) = document.fragments.get_key_value(name) else { continue };
                        known.insert(name, None);
                        let inner = measure(document, &fragment.node.selection_set.node, known)?;
                        let size = Size { fields: inner.fields.saturating_add(1), depth: inner.depth + 1 };
                        known.insert(name, Some(size));
                        size
                    }
                }
            }
        };
        sum = Size { fields: sum.fields.saturating_add(one.fields), depth: sum.depth.max(one.depth) };
    }
    Some(sum)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_graphql::parser::parse_query;

    #[test]
    fn brackets() {
        let deep = |count: usize| "{".repeat(count);
        assert!(is_shallow(&deep(64)) && !is_shallow(&deep(65)));
        assert!(is_shallow(&"{}".repeat(1000)));
        assert!(!is_shallow(&"[".repeat(65)) && !is_shallow(&"(".repeat(65)));
        for hidden in [
            format!("# {}\n{{a}}", deep(100)),
            format!("{{a(b: \"{}\\\"{}\")}}", deep(50), deep(100)),
            format!("{{a(b: \"\"\"{} \\\"\"\" \" {}\"\"\")}}", deep(50), deep(50)),
        ] {
            assert!(is_shallow(&hidden), "{hidden}");
        }
        for open in [
            format!("# x\n{}", deep(65)),
            format!("\"x\\\\\"{}", deep(65)),
            format!("\"\"{}", deep(65)),
            format!("\"\"\"x\"\"\"{}", deep(65)),
            format!("\"x\n{}", deep(65)),
        ] {
            assert!(!is_shallow(&open), "{open}");
        }
    }

    #[test]
    fn counts() {
        let of = |operations: usize, fragments: usize| {
            let operations = (0..operations).map(|it| format!("query q{it} {{ a }} "));
            let fragments = (0..fragments).map(|it| format!("fragment f{it} on Q {{ a }} "));
            has_too_many(&parse_query(operations.chain(fragments).collect::<String>()).unwrap())
        };
        assert!(!of(20, 100) && of(21, 0) && of(1, 101));
    }

    #[test]
    fn sizes() {
        let of = |query: &str| size(&parse_query(query).unwrap());
        let is = |fields, depth| Some(Size { fields, depth });
        assert_eq!(of("{ a b { c } }"), is(3, 2));
        assert_eq!(of("{ a ... { b } }"), is(3, 2));
        assert_eq!(of("query x { a } query y { a b }"), is(3, 1));
        assert_eq!(of("{ ...f ...f } fragment f on Q { a b }"), is(8, 2));
        assert_eq!(of("{ ...f } fragment f on Q { a ...f }"), None);
        assert_eq!(of("{ ...f } fragment f on Q { ...g } fragment g on Q { ...f }"), None);
        assert_eq!(of("{ ...missing a }"), is(1, 1));
        // Not used, and still there.
        assert_eq!(of("{ a } fragment f on Q { a { b } }"), is(3, 2));
        assert_eq!(of("{ a } fragment f on Q { ...f }"), None);
        // 2 to the 100.
        let mut query = "{ ...f0 }".to_string();
        for number in 0..100 {
            query += &format!(" fragment f{number} on Q {{ ...f{0} ...f{0} }}", number + 1);
        }
        query += " fragment f100 on Q { a }";
        assert_eq!(of(&query), is(usize::MAX, 102));
    }
}
