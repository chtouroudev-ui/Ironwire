//! The library was built from the same `ffi/src/lib.rt` as this crate. With
//! a library from another version, this test fails and every call panics;
//! docs/findings.md says how that was tried.

use ironwire_core::check_library;

#[test]
fn the_library_has_the_interface_of_this_crate() {
    assert_eq!(check_library(), Ok(()));
}
