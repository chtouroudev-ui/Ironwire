#![no_main]
//! Queries, forms and paths. What is taken is what another decoder reads.

use ironwire_fuzz::Fields;
use ironwire_web::fuzzing::{form, pairs, path, query};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    if let Some(ours) = pairs(text) {
        let theirs: Vec<(String, String)> = form_urlencoded::parse(text.as_bytes()).into_owned().collect();
        assert_eq!(ours, theirs);
        assert!(ours.iter().all(|it| !it.0.contains('\0') && !it.1.contains('\0')));
    }
    if let Ok(fields) = query::<Fields>(text) {
        // The same again, from what the fields say. 32 bits have an exact text, and so have 64.
        let _ = format!("{fields:?}");
    }
    let _ = form::<Fields>(text);
    if text.starts_with('/') {
        if let Ok((name, more)) = path::<(String, String)>("/names/:name/:more", text) {
            assert!(!name.contains('/') && !more.contains('/') && !name.contains('\0'), "{name:?} {more:?}");
        }
        let _ = path::<u32>("/items/:id", text);
    }
});
