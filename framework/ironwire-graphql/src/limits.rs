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

/// The size of the largest operation. None if a fragment is in itself. Looks at each fragment
/// once, however often it is used.
pub(crate) fn size(document: &ExecutableDocument) -> Option<Size> {
    let mut known = HashMap::new();
    let mut largest = Size::default();
    for (_, operation) in document.operations.iter() {
        let one = measure(document, &operation.node.selection_set.node, &mut known)?;
        largest = Size { fields: largest.fields.max(one.fields), depth: largest.depth.max(one.depth) };
    }
    Some(largest)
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
    fn sizes() {
        let of = |query: &str| size(&parse_query(query).unwrap());
        let is = |fields, depth| Some(Size { fields, depth });
        assert_eq!(of("{ a b { c } }"), is(3, 2));
        assert_eq!(of("{ a ... { b } }"), is(3, 2));
        assert_eq!(of("query x { a } query y { a b }"), is(2, 1));
        assert_eq!(of("{ ...f ...f } fragment f on Q { a b }"), is(6, 2));
        assert_eq!(of("{ ...f } fragment f on Q { a ...f }"), None);
        assert_eq!(of("{ ...f } fragment f on Q { ...g } fragment g on Q { ...f }"), None);
        assert_eq!(of("{ ...missing a }"), is(1, 1));
        // 2 to the 100.
        let mut query = "{ ...f0 }".to_string();
        for number in 0..100 {
            query += &format!(" fragment f{number} on Q {{ ...f{0} ...f{0} }}", number + 1);
        }
        query += " fragment f100 on Q { a }";
        assert_eq!(of(&query), is(usize::MAX, 102));
    }
}
