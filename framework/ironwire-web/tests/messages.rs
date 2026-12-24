//! What the compiler says about the usual mistakes, each a program in `tests/messages`.
//!
//! After a change of a message, or of the compiler, write them again with `TRYBUILD=overwrite`, and
//! read them: do they still say what to do?

#[test]
fn the_compiler_says_what_to_do() {
    let programs = trybuild::TestCases::new();
    // With one that has to pass, all are built and not only checked: some mistakes show only then.
    programs.pass("tests/messages/good/*.rs");
    programs.compile_fail("tests/messages/*.rs");
}
