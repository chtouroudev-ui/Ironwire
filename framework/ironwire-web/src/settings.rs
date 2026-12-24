//! Reads the settings of an application, or of a library for one, from
//! variables. An error names the variable, not its value, which may be a secret
//! in the wrong place. A variable without a value is as good as none.
//!
//! ```
//! use ironwire_web::settings::{optional, required};
//!
//! # fn main() -> std::io::Result<()> {
//! # let environment = |name: &str| (name == "STOCK_URL").then(|| "http://stock:8080".to_string());
//! let variable = |name: &str| std::env::var(name).ok();
//! # let variable = environment;
//! let stock = required(&variable, "STOCK_URL")?;
//! let page_size = optional(&variable, "PAGE_SIZE")?.unwrap_or(50);
//! # assert_eq!((stock.as_str(), page_size), ("http://stock:8080", 50));
//! # Ok(())
//! # }
//! ```

use std::fmt::Display;
use std::io;
use std::str::FromStr;

/// The error of a setting that makes no sense.
pub fn invalid(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what.into())
}

/// The value of a variable, if it has one.
pub fn optional<T: FromStr>(variable: &impl Fn(&str) -> Option<String>, name: &str) -> io::Result<Option<T>>
where
    T::Err: Display,
{
    let value = variable(name).map(|it| it.trim().to_string()).filter(|it| !it.is_empty());
    let parsed = value.map(|it| it.parse()).transpose();
    parsed.map_err(|error| invalid(format!("the variable {name} is not valid: {error}")))
}

/// The value of a variable, which has to have one.
pub fn required(variable: &impl Fn(&str) -> Option<String>, name: &str) -> io::Result<String> {
    optional(variable, name)?.ok_or_else(|| invalid(format!("the variable {name} is not set, or is empty")))
}

/// Values with commas between them.
pub fn list<T: FromStr>(variable: &impl Fn(&str) -> Option<String>, name: &str) -> io::Result<Option<Vec<T>>>
where
    T::Err: Display,
{
    let Some(text) = optional::<String>(variable, name)? else { return Ok(None) };
    let items = text.split(',').map(str::trim).filter(|it| !it.is_empty()).map(str::parse);
    let items: Result<Vec<T>, T::Err> = items.collect();
    items.map(Some).map_err(|error| invalid(format!("the variable {name} is not valid: {error}")))
}
