//! Which value counts.

use crate::read;
use ironwire_web::settings::{invalid, optional, required};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

type Environment = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

struct Inner {
    environment: Environment,
    /// The value of each name that a file has, and which file: the one that counts.
    files: BTreeMap<String, (String, String)>,
    asked: Mutex<BTreeSet<String>>,
}

/// The settings of an application. See the crate. A clone is the same.
#[derive(Clone)]
pub struct Settings(Arc<Inner>);

/// Where the value of a setting comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    Environment,
    /// The name of the file.
    File(String),
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Origin::Environment => f.write_str("the environment"),
            Origin::File(name) => f.write_str(name),
        }
    }
}

impl fmt::Debug for Settings {
    /// The names that were asked for, and where their values come from.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.origins()).finish()
    }
}

fn is_profile(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|it| it.is_ascii_alphanumeric() || it == b'-' || it == b'_')
}

impl Settings {
    /// Reads the files. `secrets` are the names of the settings that no file of settings
    /// may have.
    ///
    /// An error if a file cannot be read or makes no sense, if a profile has none, or if
    /// one has a secret.
    pub fn from_env(secrets: &[&str]) -> io::Result<Settings> {
        Settings::from_environment(|name| std::env::var(name).ok(), secrets)
    }

    /// As `from_env`, with the environment from somewhere else, such as in a test.
    pub fn from_environment(
        environment: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
        secrets: &[&str],
    ) -> io::Result<Settings> {
        // As `ironwire_web::settings` has it: a variable without a value is as good as none.
        let environment = move |name: &str| environment(name).filter(|it| !it.trim().is_empty());
        let directory = environment("CONFIG_DIR").map(|it| PathBuf::from(it.trim()));
        let profiles = environment("PROFILES").unwrap_or_default();
        let profiles: Vec<&str> = profiles.split(',').map(str::trim).filter(|it| !it.is_empty()).collect();

        let mut names = Vec::new();
        let base = directory.clone().unwrap_or_default().join("config.toml");
        // Without files, an application is as it was before it used this.
        if base.try_exists()? || (directory.is_some() && profiles.is_empty()) {
            names.push("config.toml".to_string());
        }
        for profile in &profiles {
            if !is_profile(profile) {
                return Err(invalid("PROFILES can only have letters, digits, - and _, with commas in between"));
            }
            names.push(format!("config.{profile}.toml"));
        }
        let mut files = BTreeMap::new();
        for name in names {
            let settings = read::settings(&directory.clone().unwrap_or_default().join(&name))?;
            if let Some(secret) = secrets.iter().find(|it| settings.contains_key(**it)) {
                return Err(invalid(format!(
                    "{name} has {secret}, which is a secret: use the environment, or {secret}_FILE"
                )));
            }
            files.extend(settings.into_iter().map(|(key, value)| (key, (value, name.clone()))));
        }
        for secret in secrets {
            let variable = format!("{secret}_FILE");
            let Some(path) = environment(&variable) else { continue };
            if environment(secret).is_some() {
                return Err(invalid(format!("{secret} and {variable} are both set")));
            }
            let text = read::text(path.trim().as_ref())
                .map_err(|it| io::Error::new(it.kind(), format!("{variable}: {it}")))?;
            let value = text.trim_end_matches(['\r', '\n']);
            if value.trim().is_empty() {
                return Err(invalid(format!("the file of {variable} is empty")));
            }
            files.insert(secret.to_string(), (value.to_string(), variable));
        }
        Ok(Settings(Arc::new(Inner { environment: Box::new(environment), files, asked: Mutex::default() })))
    }

    fn find(&self, name: &str) -> Option<(String, Origin)> {
        let from_environment = (self.0.environment)(name).map(|it| (it, Origin::Environment));
        from_environment.or_else(|| self.0.files.get(name).map(|it| (it.0.clone(), Origin::File(it.1.clone()))))
    }

    /// The value of a setting, as text.
    pub fn get(&self, name: &str) -> Option<String> {
        self.0.asked.lock().unwrap_or_else(|it| it.into_inner()).insert(name.to_string());
        self.find(name).map(|it| it.0)
    }

    /// All settings, for the `from_variables` of a configuration.
    pub fn variables(&self) -> impl Fn(&str) -> Option<String> + Send + Sync + 'static {
        let settings = self.clone();
        move |name| settings.get(name)
    }

    /// The value of a setting, if it has one. The error names the setting.
    pub fn optional<T: FromStr>(&self, name: &str) -> io::Result<Option<T>>
    where
        T::Err: fmt::Display,
    {
        optional(&self.variables(), name)
    }

    /// The value of a setting, which has to have one.
    pub fn required(&self, name: &str) -> io::Result<String> {
        required(&self.variables(), name)
    }

    /// Where the value of each setting comes from that was asked for and has one.
    pub fn origins(&self) -> BTreeMap<String, Origin> {
        let asked = self.0.asked.lock().unwrap_or_else(|it| it.into_inner());
        asked.iter().filter_map(|it| Some((it.clone(), self.find(it)?.1))).collect()
    }

    /// Call it once all settings were read. An error if a file has one that nobody asked
    /// for, which is most often a name with a mistake.
    ///
    /// The log and OpenTelemetry read the environment themselves, so `RUST_LOG`,
    /// `LOG_FORMAT` and `OTEL_...` have no effect in a file, and this says so.
    pub fn check_unused(&self) -> io::Result<()> {
        let asked = self.0.asked.lock().unwrap_or_else(|it| it.into_inner());
        let unused = self.0.files.iter().filter(|it| !asked.contains(it.0));
        let unused: Vec<String> = unused.map(|(name, (_, file))| format!("{name} in {file}")).collect();
        if unused.is_empty() {
            return Ok(());
        }
        Err(invalid(format!("nobody reads these settings: {}", unused.join(", "))))
    }
}
