//! Links the prebuilt libironwire_core.so. It runs no Bazel.

use std::env;
use std::path::PathBuf;

const VARIABLE: &str = "IRONWIRE_CORE_LIB_DIR";

fn main() {
    println!("cargo::rerun-if-env-changed={VARIABLE}");
    let Some(dir) = env::var_os(VARIABLE).filter(|it| !it.is_empty()).map(PathBuf::from) else {
        println!("cargo::error={VARIABLE} is not set: it has to name the directory of libironwire_core.so");
        return;
    };
    let library = dir.join("libironwire_core.so");
    println!("cargo::rerun-if-changed={}", library.display());
    if !library.is_file() {
        println!(
            "cargo::error={} does not exist: from the repository root, run scripts/fetch-core.sh \
             (prebuilt, no Bazel) or scripts/build-core.sh, or set {VARIABLE} to the directory that has it",
            library.display()
        );
        return;
    }
    let dir = dir.canonicalize().expect("the directory was just read");
    // What cargo runs finds the libraries in the output directories of build
    // scripts, so tests and `cargo run` of a program that depends on this
    // package need nothing more.
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets it"));
    let copy = out.join("libironwire_core.so");
    // A new file, since a running program may have the old one mapped.
    let _ = std::fs::remove_file(&copy);
    std::fs::copy(&library, &copy).expect("cannot copy the library");
    println!("cargo::rustc-link-search=native={}", out.display());
    println!("cargo::rustc-link-lib=dylib=ironwire_core");
    // To run without cargo, a program needs its own rpath, with the directory
    // that its build script gets as DEP_IRONWIRE_CORE_LIB_DIR. This one only
    // reaches the tests and examples of this package.
    println!("cargo::rustc-link-arg=-Wl,-rpath,{}", dir.display());
    println!("cargo::metadata=LIB_DIR={}", dir.display());
}
