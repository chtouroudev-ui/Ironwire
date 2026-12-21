//! Reads corpus/heads and what native Rattle answered for it.
#![allow(dead_code)]

use ironwire_core::{Head, HeadError, Version, parse_head};
use std::collections::HashMap;
use std::path::PathBuf;

pub struct File {
    pub name: String,
    pub bytes: Vec<u8>,
    /// The second column of expected.tsv, such as `complete 3 1 0 18`.
    pub expected: String,
}

fn corpus() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/heads"))
}

/// The 120 files, 62 valid and 58 invalid.
pub fn files() -> Vec<File> {
    let table = std::fs::read_to_string(corpus().join("expected.tsv")).unwrap();
    let files: Vec<File> = table
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let (name, expected) = line.split_once('\t').unwrap();
            let bytes = std::fs::read(corpus().join(name)).unwrap();
            File { name: name.to_string(), bytes, expected: expected.to_string() }
        })
        .collect();
    let valid = files.iter().filter(|it| it.expected.starts_with("complete ")).count();
    assert_eq!((valid, files.len()), (62, 120), "the corpus changed");
    files
}

/// An answer in the words of expected.tsv, which has no version.
pub fn in_expected_words(head: Head) -> String {
    match head {
        Head::Complete(it) => {
            format!("complete {} {} {} {}", it.method_len, it.target_len, it.field_count, it.end)
        }
        Head::Partial => "Partial".to_string(),
        Head::Invalid(
            HeadError::BadMethod | HeadError::BadTarget | HeadError::BadVersion | HeadError::LineTooLong,
        ) => "BadLine".to_string(),
        Head::Invalid(HeadError::BadField | HeadError::TooManyFields | HeadError::BlockTooLong) => {
            "BadHeaders".to_string()
        }
    }
}

/// An answer in the words of ffi/native, which has everything.
pub fn in_native_words(head: Head) -> String {
    match head {
        Head::Complete(it) => {
            let version = match it.version {
                Version::Http10 => 10,
                Version::Http11 => 11,
            };
            format!("complete {} {} {version} {} {}", it.method_len, it.target_len, it.field_count, it.end)
        }
        Head::Partial => "partial".to_string(),
        Head::Invalid(error) => format!("invalid {error:?}"),
    }
}

/// What native Rattle answers for each file and prefix length. It is made by
/// scripts/build-core.sh, beside the library.
pub fn native() -> HashMap<(String, usize), String> {
    let path = PathBuf::from(env!("IRONWIRE_CORE_LIB_DIR")).join("native.tsv");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}; run scripts/build-core.sh", path.display()));
    text.lines()
        .map(|line| {
            let mut words = line.split('\t');
            let name = words.next().unwrap().to_string();
            let length = words.next().unwrap().parse().unwrap();
            ((name, length), words.next().unwrap().to_string())
        })
        .collect()
}

/// Parses every file once; the number of answers that differ from expected.tsv.
pub fn wrong_answers(files: &[File]) -> usize {
    files.iter().filter(|it| in_expected_words(parse_head(&it.bytes)) != it.expected).count()
}
