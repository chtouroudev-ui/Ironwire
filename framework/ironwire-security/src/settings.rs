//! Reads settings from variables. An error names the variable, not its value,
//! which may be a secret in the wrong place.

use std::fmt::Display;
use std::io;
use std::str::FromStr;

pub(crate) fn invalid(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what.into())
}

pub(crate) fn optional<T: FromStr>(variable: &impl Fn(&str) -> Option<String>, name: &str) -> io::Result<Option<T>>
where
    T::Err: Display,
{
    let value = variable(name).map(|it| it.trim().to_string()).filter(|it| !it.is_empty());
    let parsed = value.map(|it| it.parse()).transpose();
    parsed.map_err(|error| invalid(format!("the variable {name} is not valid: {error}")))
}

pub(crate) fn required(variable: &impl Fn(&str) -> Option<String>, name: &str) -> io::Result<String> {
    optional(variable, name)?.ok_or_else(|| invalid(format!("the variable {name} is not set")))
}

/// Values with commas between them.
pub(crate) fn list<T: FromStr>(variable: &impl Fn(&str) -> Option<String>, name: &str) -> io::Result<Option<Vec<T>>>
where
    T::Err: Display,
{
    let Some(text) = optional::<String>(variable, name)? else { return Ok(None) };
    let items = text.split(',').map(str::trim).filter(|it| !it.is_empty()).map(str::parse);
    let items: Result<Vec<T>, T::Err> = items.collect();
    items.map(Some).map_err(|error| invalid(format!("the variable {name} is not valid: {error}")))
}
