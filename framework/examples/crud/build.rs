//! Lets the program find libironwire_core.so next to itself, so that the two
//! files can be copied anywhere. (`cargo run` finds it by itself.)

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-link-arg-bins=-Wl,-rpath,$ORIGIN");
}
