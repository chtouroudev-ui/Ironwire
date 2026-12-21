//! The library's answers against corpus/heads and against native Rattle.

mod common;

use common::{files, in_expected_words, in_native_words, native};
use ironwire_core::{Head, parse_head};

#[test]
fn every_file_gets_the_expected_answer() {
    for file in files() {
        assert_eq!(in_expected_words(parse_head(&file.bytes)), file.expected, "{}", file.name);
    }
}

#[test]
fn every_strict_prefix_of_a_valid_head_is_partial() {
    let mut count = 0;
    for file in files() {
        let Head::Complete(it) = parse_head(&file.bytes) else { continue };
        for k in 0..it.end {
            assert_eq!(parse_head(&file.bytes[..k]), Head::Partial, "{} cut at {k}", file.name);
            count += 1;
        }
    }
    println!("{count} prefixes");
    assert!(count > 10_000, "only {count} prefixes");
}

/// Every prefix of every file, the invalid ones too: status, error, version
/// and all numbers.
#[test]
fn every_prefix_agrees_with_native_rattle() {
    let native = native();
    let mut count = 0;
    for file in files() {
        for k in 0..=file.bytes.len() {
            let here = in_native_words(parse_head(&file.bytes[..k]));
            assert_eq!(Some(&here), native.get(&(file.name.clone(), k)), "{} cut at {k}", file.name);
            count += 1;
        }
    }
    println!("{count} prefixes");
    assert_eq!(count, native.len());
}

#[test]
fn empty_slices_are_partial() {
    let some = [b'G'; 8];
    assert_eq!(parse_head(&[]), Head::Partial);
    assert_eq!(parse_head(&some[8..]), Head::Partial);
    assert_eq!(parse_head(&Vec::new()), Head::Partial);
}

#[test]
fn alignment_does_not_matter() {
    let files = files();
    let longest = files.iter().map(|it| it.bytes.len()).max().unwrap();
    let mut room = vec![0u8; longest + 256];
    for file in files {
        for offset in 0..65 {
            // Bytes around the slice that would change the answer if read.
            room.fill(b'A');
            room[offset..][..file.bytes.len()].copy_from_slice(&file.bytes);
            let answer = parse_head(&room[offset..][..file.bytes.len()]);
            assert_eq!(in_expected_words(answer), file.expected, "{} at offset {offset}", file.name);
        }
    }
}

/// Puts each prefix right before a page that cannot be read, so a read past
/// the slice's end, as from a SIMD load, kills the process.
#[test]
fn nothing_is_read_past_the_end() {
    const PAGE: usize = 4096;
    let files = files();
    let longest = files.iter().map(|it| it.bytes.len()).max().unwrap();
    let readable = longest.div_ceil(PAGE) * PAGE;
    // SAFETY: a new private mapping, whose last page is then closed.
    let room = unsafe {
        let start = libc::mmap(
            std::ptr::null_mut(),
            readable + PAGE,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        );
        assert_ne!(start, libc::MAP_FAILED);
        assert_eq!(libc::mprotect(start.add(readable), PAGE, libc::PROT_NONE), 0);
        std::slice::from_raw_parts_mut(start.cast::<u8>(), readable)
    };
    for file in files {
        for k in 0..=file.bytes.len() {
            room[readable - k..].copy_from_slice(&file.bytes[..k]);
            assert_eq!(parse_head(&room[readable - k..]), parse_head(&file.bytes[..k]), "{} cut at {k}", file.name);
        }
    }
}
