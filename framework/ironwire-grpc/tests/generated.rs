//! `tests/proto/talk.v1.rs` is what a `build.rs` would make. `WRITE=1 cargo test -p ironwire-grpc --test generated` makes it
//! again.

use std::path::Path;

#[test]
fn it_is_up_to_date() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/proto");
    let out = std::env::temp_dir().join(format!("ironwire-grpc-{}", std::process::id()));
    std::fs::create_dir_all(&out).unwrap();
    let files = protox::compile(["talk.proto"], [&folder]).unwrap();
    tonic_prost_build::configure().out_dir(&out).compile_fds(files).unwrap();
    let new = std::fs::read_to_string(out.join("talk.v1.rs")).unwrap();
    std::fs::remove_dir_all(&out).unwrap();
    let old = folder.join("talk.v1.rs");
    if std::env::var_os("WRITE").is_some() {
        std::fs::write(&old, &new).unwrap();
    }
    assert_eq!(std::fs::read_to_string(old).unwrap().replace("\r\n", "\n"), new);
}
