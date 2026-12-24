#![no_main]
//! Files with settings, and what the settings mean.

use ironwire_config::Settings;
use ironwire_web::{Config, TlsConfig};
use libfuzzer_sys::fuzz_target;
use std::path::PathBuf;
use std::sync::LazyLock;

static FOLDER: LazyLock<PathBuf> = LazyLock::new(|| {
    let folder = PathBuf::from("/dev/shm").join(format!("ironwire-fuzz-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    folder
});

fuzz_target!(|bytes: &[u8]| {
    std::fs::write(FOLDER.join("config.toml"), bytes).unwrap();
    let folder = FOLDER.to_str().unwrap().to_string();
    let settings = Settings::from_environment(move |name| (name == "CONFIG_DIR").then(|| folder.clone()), &["SECRET"]);
    let Ok(settings) = settings else { return };
    assert!(settings.get("SECRET").is_none(), "a secret cannot come from here");
    let _ = Config::from_variables(settings.variables());
    let _ = TlsConfig::from_variables(settings.variables());
    let _ = settings.check_unused();
    let _ = format!("{settings:?}");
});
