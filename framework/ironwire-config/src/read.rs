//! Reads one file, and gives its settings the names of variables.

use ironwire_web::settings::invalid;
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::Path;
use toml::{Table, Value};

/// No file of settings is as long as this.
const LONGEST: u64 = 1 << 20;

/// The text of a file. An error names the file.
pub fn text(path: &Path) -> io::Result<String> {
    let named = |error: io::Error| io::Error::new(error.kind(), format!("cannot read {}: {error}", path.display()));
    let mut text = String::new();
    std::fs::File::open(path).and_then(|it| it.take(LONGEST + 1).read_to_string(&mut text)).map_err(named)?;
    if text.len() as u64 > LONGEST {
        return Err(invalid(format!("{} is longer than 1 MiB", path.display())));
    }
    Ok(text)
}

/// The settings of a file of TOML.
pub fn settings(path: &Path) -> io::Result<BTreeMap<String, String>> {
    let text = text(path)?;
    let table: Table = text.parse().map_err(|error: toml::de::Error| {
        // Its own text shows the line, and with it the value.
        let line = error.span().map_or(1, |it| text[..it.start.min(text.len())].matches('\n').count() + 1);
        invalid(format!("{}, line {line}: this is no TOML", path.display()))
    })?;
    let mut all = BTreeMap::new();
    add(&table, "", &mut all).map_err(|what| invalid(format!("{}: {what}", path.display())))?;
    Ok(all)
}

fn add(table: &Table, before: &str, all: &mut BTreeMap<String, String>) -> Result<(), String> {
    for (key, value) in table {
        let is_plain = |it: u8| it.is_ascii_alphanumeric() || it == b'_' || it == b'-';
        if key.is_empty() || !key.bytes().all(is_plain) {
            return Err(format!("{key:?} cannot be the name of a setting"));
        }
        let name = format!("{before}{}", key.to_ascii_uppercase().replace('-', "_"));
        if let Value::Table(table) = value {
            add(table, &format!("{name}_"), all)?;
            continue;
        }
        let value = match value {
            Value::Array(list) => {
                let list: Option<Vec<_>> = list.iter().map(|it| single(it).filter(|it| !it.contains(','))).collect();
                list.map(|it| it.join(","))
            }
            it => single(it),
        };
        let value = value.ok_or_else(|| format!("{name} has a list of lists, of tables, or of values with a comma"))?;
        if all.insert(name.clone(), value).is_some() {
            return Err(format!("{name} is there twice, in two ways to write it"));
        }
    }
    Ok(())
}

fn single(value: &Value) -> Option<String> {
    match value {
        Value::String(it) => Some(it.clone()),
        Value::Integer(it) => Some(it.to_string()),
        Value::Float(it) => Some(it.to_string()),
        Value::Boolean(it) => Some(it.to_string()),
        Value::Datetime(it) => Some(it.to_string()),
        Value::Array(_) | Value::Table(_) => None,
    }
}
