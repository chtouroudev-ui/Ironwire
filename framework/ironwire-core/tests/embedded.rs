//! A program is one file: the library is inside it, unchanged, and is loaded
//! from there. With `IRONWIRE_CORE_LINK=dynamic` there is nothing to test here.

use ironwire_core::{Head, parse_head};

/// One test, since the first call of the process has to be here.
#[test]
fn the_library_is_the_one_inside_the_program() {
    let maps = || std::fs::read_to_string("/proc/self/maps").unwrap();
    if maps().contains("/libironwire_core.so") {
        println!("this program is linked to the library's file");
        return;
    }
    // Threads that meet at the first call, on small stacks.
    let gate = std::sync::Barrier::new(16);
    std::thread::scope(|scope| {
        for _ in 0..16 {
            let call = || {
                gate.wait();
                assert!(matches!(parse_head(b"GET / HTTP/1.1\r\n\r\n"), Head::Complete(_)));
            };
            std::thread::Builder::new().stack_size(32 << 10).spawn_scoped(scope, call).unwrap();
        }
    });
    let maps = maps();
    let files: std::collections::HashSet<_> =
        maps.lines().filter(|it| it.contains("ironwire_core.so")).map(|it| it.split_whitespace().nth(4)).collect();
    assert_eq!(files.len(), 1, "it is loaded once: {maps}");
    assert!(maps.contains("/memfd:libironwire_core.so"), "it is loaded from memory: {maps}");

    // The file that the build was given, which `.cargo/config.toml` names.
    let Some(folder) = std::env::var_os("IRONWIRE_CORE_LIB_DIR") else { return };
    let library = std::fs::read(std::path::Path::new(&folder).join("libironwire_core.so")).unwrap();
    let program = std::fs::read(std::env::current_exe().unwrap()).unwrap();
    let starts = places(&program, &library[..64]);
    assert!(starts.iter().any(|&it| program[it..].starts_with(&library)), "the program has the library, byte for byte");
}

/// Where `part` is in `all`.
fn places(all: &[u8], part: &[u8]) -> Vec<usize> {
    all.windows(part.len()).enumerate().filter(|(_, it)| *it == part).map(|(at, _)| at).collect()
}
