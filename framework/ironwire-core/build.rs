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
            "cargo::error={} does not exist: run scripts/build-core.sh from the repository root, \
             or set {VARIABLE} to the directory that has it",
            library.display()
        );
        return;
    }
    let dir = dir.canonicalize().expect("the directory was just read");
    println!("cargo::rustc-link-search=native={}", dir.display());
    println!("cargo::rustc-link-lib=dylib=ironwire_core");
    // This reaches the tests and examples of this package only. A program
    // that depends on it gets the directory as DEP_IRONWIRE_CORE_LIB_DIR.
    println!("cargo::rustc-link-arg=-Wl,-rpath,{}", dir.display());
    println!("cargo::metadata=LIB_DIR={}", dir.display());
}
