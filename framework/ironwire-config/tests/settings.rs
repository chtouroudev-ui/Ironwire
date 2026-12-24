use ironwire_config::{Origin, Settings};
use ironwire_web::Config;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

/// A directory with files, until the end of the test.
struct Files(PathBuf);

impl Files {
    fn new(files: &[(&str, &str)]) -> Files {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let name = format!("ironwire-config-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir(&path).unwrap();
        for (name, text) in files {
            std::fs::write(path.join(name), text).unwrap();
        }
        Files(path)
    }

    fn read(&self, variables: &[(&str, &str)]) -> io::Result<Settings> {
        let mut all: Vec<_> = variables.iter().map(|it| (it.0.to_string(), it.1.to_string())).collect();
        all.push(("CONFIG_DIR".to_string(), self.0.to_str().unwrap().to_string()));
        let find = move |name: &str| all.iter().find(|it| it.0 == name).map(|it| it.1.clone());
        Settings::from_environment(find, &["DATABASE_URL"])
    }

    #[track_caller]
    fn refuses(&self, variables: &[(&str, &str)]) -> String {
        self.read(variables).expect_err("it should be refused").to_string()
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn which_value_counts() {
    let files = Files::new(&[
        (
            "config.toml",
            "port = 1\nmax-body-bytes = 2\nIDLE_TIMEOUT_SECONDS = 3\naccess_log = false\n[stock]\nurl = 'base'\nretries = 4",
        ),
        ("config.prod.toml", "max_body_bytes = 20\nstock.url = 'prod'\nregion = 'all'"),
        ("config.eu.toml", "region = 'eu'"),
    ]);
    let base = files.read(&[]).unwrap();
    let config = Config::from_variables(base.variables()).unwrap();
    assert_eq!((config.address.port(), config.max_body, config.access_log), (1, 2, false));
    assert_eq!(config.idle_timeout.as_secs(), 3);
    assert_eq!(
        (base.get("STOCK_URL").as_deref(), base.optional::<u32>("STOCK_RETRIES").unwrap()),
        (Some("base"), Some(4))
    );
    assert_eq!(base.get("REGION"), None);

    let values = |variables: &[(&str, &str)]| {
        let settings = files.read(variables).unwrap();
        ["PORT", "MAX_BODY_BYTES", "STOCK_URL", "REGION"].map(|it| settings.get(it).unwrap_or_default())
    };
    assert_eq!(values(&[("PROFILES", "prod")]), ["1", "20", "prod", "all"]);
    assert_eq!(values(&[("PROFILES", " prod, eu ")]), ["1", "20", "prod", "eu"]);
    assert_eq!(values(&[("PROFILES", "eu,prod")]), ["1", "20", "prod", "all"]);
    assert_eq!(values(&[("PROFILES", "prod"), ("PORT", "9"), ("STOCK_URL", "mine")]), ["9", "20", "mine", "all"]);
    // As everywhere: a variable without a value is as good as none.
    assert_eq!(values(&[("PORT", " "), ("PROFILES", "")]), ["1", "2", "base", ""]);

    let settings = files.read(&[("PROFILES", "prod"), ("PORT", "9")]).unwrap();
    for name in ["PORT", "MAX_BODY_BYTES", "ACCESS_LOG", "NOTHING"] {
        settings.get(name);
    }
    let origins: Vec<_> = settings.origins().into_iter().collect();
    let file = |name: &str| Origin::File(name.to_string());
    let wanted = [
        ("ACCESS_LOG", file("config.toml")),
        ("MAX_BODY_BYTES", file("config.prod.toml")),
        ("PORT", Origin::Environment),
    ];
    assert_eq!(origins, wanted.map(|it| (it.0.to_string(), it.1)));
}

#[test]
fn how_values_are_written() {
    let text = "a = 'x y'\nb = 1.5\nc = true\nd = 2026-12-22T10:00:00Z\ne = ['a', 'b', 3]\nf = []\ng = '''\nq\"'''";
    let settings = Files::new(&[("config.toml", text)]).read(&[]).unwrap();
    let all = ["A", "B", "C", "D", "E", "F", "G"].map(|it| settings.get(it).unwrap());
    assert_eq!(all, ["x y", "1.5", "true", "2026-12-22T10:00:00Z", "a,b,3", "", "q\""]);
    assert_eq!(settings.required("F").unwrap_err().to_string(), "the variable F is not set, or is empty");
}

#[test]
fn a_name_with_a_mistake() {
    let files =
        Files::new(&[("config.toml", "port = 1\nmax_body_byte = 2"), ("config.prod.toml", "rust_log = 'debug'")]);
    let settings = files.read(&[("PROFILES", "prod")]).unwrap();
    Config::from_variables(settings.variables()).unwrap();
    let error = settings.check_unused().unwrap_err().to_string();
    assert_eq!(error, "nobody reads these settings: MAX_BODY_BYTE in config.toml, RUST_LOG in config.prod.toml");
    settings.get("MAX_BODY_BYTE");
    settings.get("RUST_LOG");
    settings.check_unused().unwrap();
}

#[test]
fn files_that_make_no_sense() {
    let is_refused = |text: &str, why: &str| {
        let error = Files::new(&[("config.toml", text)]).refuses(&[]);
        assert!(error.contains("config.toml") && error.contains(why), "{text}: {error}");
        assert!(!error.contains("hunter2"), "{error}");
    };
    is_refused("a = 1\nb = hunter2", "line 2: this is no TOML");
    is_refused("password = 'hunter2'\npassword = 'hunter2'", "line 2: this is no TOML");
    is_refused("a = 'hunter2", "line 1: this is no TOML");
    is_refused("a-b = 'hunter2'\na_b = 'hunter2'", "A_B is there twice");
    is_refused("a.b = 'hunter2'\nA_B = 'hunter2'", "A_B is there twice");
    is_refused("a = [['hunter2']]", "A has a list");
    is_refused("a = ['hunter2,b']", "A has a list");
    is_refused("[[a]]\nb = 'hunter2'", "A has a list");
    is_refused("'a b' = 'hunter2'", "\"a b\" cannot be");
    is_refused("'' = 'hunter2'", "cannot be");
    is_refused(&format!("a = '{}'", "x".repeat(1 << 20)), "longer than 1 MiB");
    // A mistake in a value: the error has the name.
    let files = Files::new(&[("config.toml", "port = 'hunter2'")]);
    let error = Config::from_variables(files.read(&[]).unwrap().variables()).unwrap_err().to_string();
    assert!(error.contains("PORT") && !error.contains("hunter2"), "{error}");
}

#[test]
fn files_that_are_not_there() {
    let empty = Files::new(&[]);
    assert!(empty.refuses(&[]).contains("config.toml"), "CONFIG_DIR says that there is one");
    let some = Files::new(&[("config.prod.toml", "a = 1")]);
    assert_eq!(some.read(&[("PROFILES", "prod")]).unwrap().get("A").as_deref(), Some("1"));
    assert!(some.refuses(&[("PROFILES", "prod,pord")]).contains("config.pord.toml"));
    for bad in ["../prod", "a/b", "prod;eu", "."] {
        assert!(some.refuses(&[("PROFILES", bad)]).contains("PROFILES can only"), "{bad}");
    }
    // Without files and variables, nothing changes.
    let none = Settings::from_environment(|_| None, &["DATABASE_URL"]).unwrap();
    assert!(none.get("PORT").is_none() && none.check_unused().is_ok());
}

#[test]
fn secrets() {
    let files = Files::new(&[("config.toml", "port = 1"), ("url", "postgres://a:hunter2@db/x\r\n"), ("empty", " \n")]);
    let path = |name: &str| files.0.join(name).to_str().unwrap().to_string();
    let settings = files.read(&[("DATABASE_URL_FILE", &path("url"))]).unwrap();
    assert_eq!(settings.get("DATABASE_URL").as_deref(), Some("postgres://a:hunter2@db/x"));
    let shown = format!("{settings:?}");
    assert!(shown.contains("DATABASE_URL_FILE") && !shown.contains("hunter2"), "{shown}");
    // Only for those that are secrets.
    let other = files.read(&[("PORT_FILE", &path("url")), ("DATABASE_URL", "x")]).unwrap();
    assert_eq!((other.get("PORT").as_deref(), other.get("DATABASE_URL").as_deref()), (Some("1"), Some("x")));

    let both = files.refuses(&[("DATABASE_URL_FILE", &path("url")), ("DATABASE_URL", "hunter2")]);
    assert!(both.contains("both set") && !both.contains("hunter2"), "{both}");
    assert!(files.refuses(&[("DATABASE_URL_FILE", &path("empty"))]).contains("is empty"));
    assert!(files.refuses(&[("DATABASE_URL_FILE", &path("none"))]).contains("DATABASE_URL_FILE: cannot read"));
    for text in ["database_url = 'hunter2'", "[database]\nurl = 'hunter2'", "Database-Url = 'hunter2'"] {
        let error = Files::new(&[("config.toml", text)]).refuses(&[]);
        assert!(error.contains("DATABASE_URL, which is a secret") && !error.contains("hunter2"), "{error}");
    }
}
