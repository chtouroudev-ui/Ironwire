//! Reads the parameters of a path or a query into a type that is `Deserialize`.
//!
//! Its errors are written for the client: they say which field is wrong and
//! what it must be, never the name of a type.

use crate::InvalidField;
use ironwire_core::check_value;
use serde::Deserialize;
use serde::de::value::StrDeserializer;
use serde::de::{self, DeserializeSeed, Deserializer, IntoDeserializer, Visitor};
use std::borrow::Cow;
use std::fmt::Display;

/// Names and decoded values, in their order.
pub(crate) struct Params<'a> {
    all: Vec<(Cow<'a, str>, Cow<'a, str>)>,
    /// Whether a browser has made them of what somebody filled in.
    is_form: bool,
}

fn invalid(field: &str, message: &str) -> InvalidField {
    InvalidField { field: field.to_string(), message: message.to_string() }
}

/// The text that `raw` encodes. `ironwire_core::check_value`, which is proven,
/// refuses a bad escape, a NUL and, in a path, a hidden `/`.
fn decode(raw: &str, in_path: bool) -> Option<Cow<'_, str>> {
    check_value(raw.as_bytes(), !in_path)?;
    percent_encoding::percent_decode_str(raw).decode_utf8().ok()
}

impl<'a> Params<'a> {
    /// The parameters of a path that matched `pattern`.
    pub fn of_path(pattern: &'a str, path: &'a str) -> Result<Params<'a>, InvalidField> {
        let mut all = Vec::new();
        for name in pattern.split('/').filter_map(|it| it.strip_prefix(':')) {
            let raw = ironwire_core::param(pattern.as_bytes(), path.as_bytes(), all.len());
            let raw = raw.and_then(|it| std::str::from_utf8(it).ok());
            let value = raw.and_then(|it| decode(it, true)).ok_or_else(|| invalid(name, "is not valid"))?;
            all.push((Cow::Borrowed(name), value));
        }
        Ok(Params { all, is_form: false })
    }

    /// The pairs of a query. `+` is a space, as in a form.
    pub fn of_query(query: &'a str) -> Result<Params<'a>, InvalidField> {
        let text = |raw: &'a str| {
            if raw.contains('+') {
                decode(&raw.replace('+', " "), false).map(|it| Cow::Owned(it.into_owned()))
            } else {
                decode(raw, false)
            }
        };
        let mut all = Vec::new();
        for pair in query.split('&').filter(|it| !it.is_empty()) {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let name = text(name).ok_or_else(|| invalid("", "a name is not valid"))?;
            let value = text(value).ok_or_else(|| invalid(&name, "is not valid"))?;
            all.push((name, value));
        }
        Ok(Params { all, is_form: false })
    }

    /// The fields of a form. For what was left empty, `None` will do, and a box that was
    /// ticked is `true`.
    pub fn of_form(body: &'a str) -> Result<Params<'a>, InvalidField> {
        Ok(Params { is_form: true, ..Params::of_query(body)? })
    }

    pub fn read<T: for<'de> Deserialize<'de>>(self) -> Result<T, InvalidField> {
        T::deserialize(self).map_err(|it| it.0)
    }
}

/// An error about one field, or about none yet.
#[derive(Debug)]
pub(crate) struct ParamError(InvalidField);

impl ParamError {
    fn at(mut self, field: &str) -> ParamError {
        if self.0.field.is_empty() {
            self.0.field = field.to_string();
        }
        self
    }
}

impl Display for ParamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.0.field, self.0.message)
    }
}

impl std::error::Error for ParamError {}

impl de::Error for ParamError {
    /// The text can come from anywhere, so it is not for the client.
    fn custom<T: Display>(_: T) -> ParamError {
        ParamError(invalid("", "is not valid"))
    }

    fn invalid_type(_: de::Unexpected<'_>, _: &dyn de::Expected) -> ParamError {
        ParamError(invalid("", "has the wrong type"))
    }

    fn unknown_variant(_: &str, _: &'static [&'static str]) -> ParamError {
        ParamError(invalid("", "is not one of the allowed values"))
    }

    fn missing_field(field: &'static str) -> ParamError {
        ParamError(invalid(field, "is required"))
    }

    fn unknown_field(field: &str, _: &'static [&'static str]) -> ParamError {
        ParamError(invalid(field, "is not known"))
    }

    fn duplicate_field(field: &'static str) -> ParamError {
        ParamError(invalid(field, "is given twice"))
    }
}

impl<'a> Params<'a> {
    /// The one value there is.
    fn one(self) -> Result<Named<'a>, ParamError> {
        let mut all = self.all.into_iter();
        match (all.next(), all.next()) {
            (Some((name, value)), None) => Ok(Named(name, Value(value, self.is_form))),
            _ => Err(ParamError(invalid("", "needs exactly one value"))),
        }
    }
}

macro_rules! one_value {
    ($($method:ident)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ParamError> {
            let Named(name, value) = self.one()?;
            value.$method(visitor).map_err(|it| it.at(&name))
        }
    )*};
}

impl<'de> Deserializer<'de> for Params<'_> {
    type Error = ParamError;

    one_value! {
        deserialize_bool deserialize_i8 deserialize_i16 deserialize_i32 deserialize_i64 deserialize_i128
        deserialize_u8 deserialize_u16 deserialize_u32 deserialize_u64 deserialize_u128 deserialize_f32
        deserialize_f64 deserialize_char deserialize_str deserialize_string deserialize_bytes
        deserialize_byte_buf deserialize_identifier
    }

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ParamError> {
        self.deserialize_map(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ParamError> {
        if self.all.is_empty() { visitor.visit_none() } else { visitor.visit_some(self) }
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ParamError> {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, ParamError> {
        visitor.visit_unit()
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ParamError> {
        visitor.visit_unit()
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, ParamError> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ParamError> {
        visitor.visit_seq(Items { left: self.all.into_iter(), is_form: self.is_form, value: None })
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, _: usize, visitor: V) -> Result<V::Value, ParamError> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: usize,
        visitor: V,
    ) -> Result<V::Value, ParamError> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ParamError> {
        visitor.visit_map(Items { left: self.all.into_iter(), is_form: self.is_form, value: None })
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, ParamError> {
        self.deserialize_map(visitor)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, ParamError> {
        let Named(field, value) = self.one()?;
        value.deserialize_enum(name, variants, visitor).map_err(|it| it.at(&field))
    }
}

struct Named<'a>(Cow<'a, str>, Value<'a>);

struct Items<'a> {
    left: std::vec::IntoIter<(Cow<'a, str>, Cow<'a, str>)>,
    is_form: bool,
    /// The value of the name that was read last.
    value: Option<Named<'a>>,
}

impl<'de> de::SeqAccess<'de> for Items<'_> {
    type Error = ParamError;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, ParamError> {
        let Some((name, value)) = self.left.next() else { return Ok(None) };
        seed.deserialize(Value(value, self.is_form)).map(Some).map_err(|it| it.at(&name))
    }
}

impl<'de> de::MapAccess<'de> for Items<'_> {
    type Error = ParamError;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>, ParamError> {
        let Some((name, value)) = self.left.next() else { return Ok(None) };
        let key: StrDeserializer<'_, ParamError> = (&*name).into_deserializer();
        let key = seed.deserialize(key)?;
        self.value = Some(Named(name, Value(value, self.is_form)));
        Ok(Some(key))
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, ParamError> {
        let Named(name, value) = self.value.take().expect("serde asks for a value after its key");
        seed.deserialize(value).map_err(|it| it.at(&name))
    }
}

/// One value, as text, and whether it is of a form. Its type says what it is read as.
struct Value<'a>(Cow<'a, str>, bool);

macro_rules! parsed {
    ($($method:ident $visit:ident $message:literal,)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ParamError> {
            // Rust would take `+5` for a number.
            if self.0.starts_with('+') {
                return Err(ParamError(invalid("", $message)));
            }
            match self.0.parse() {
                Ok(value) => visitor.$visit(value),
                Err(_) => Err(ParamError(invalid("", $message))),
            }
        }
    )*};
}

impl<'de> Deserializer<'de> for Value<'_> {
    type Error = ParamError;

    parsed! {
        deserialize_i8 visit_i8 "must be a whole number in range",
        deserialize_i16 visit_i16 "must be a whole number in range",
        deserialize_i32 visit_i32 "must be a whole number in range",
        deserialize_i64 visit_i64 "must be a whole number in range",
        deserialize_i128 visit_i128 "must be a whole number in range",
        deserialize_u8 visit_u8 "must be a whole number in range",
        deserialize_u16 visit_u16 "must be a whole number in range",
        deserialize_u32 visit_u32 "must be a whole number in range",
        deserialize_u64 visit_u64 "must be a whole number in range",
        deserialize_u128 visit_u128 "must be a whole number in range",
        deserialize_f32 visit_f32 "must be a number",
        deserialize_f64 visit_f64 "must be a number",
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ParamError> {
        match &*self.0 {
            "true" => visitor.visit_bool(true),
            // What a browser sends for a box that was ticked.
            "on" if self.1 => visitor.visit_bool(true),
            "false" => visitor.visit_bool(false),
            _ => Err(ParamError(invalid("", "must be true or false"))),
        }
    }

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ParamError> {
        visitor.visit_string(self.0.into_owned())
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ParamError> {
        // A browser also sends a field in which nobody wrote anything.
        if self.1 && self.0.is_empty() { visitor.visit_none() } else { visitor.visit_some(self) }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, ParamError> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, ParamError> {
        visitor.visit_enum((&*self.0).into_deserializer())
    }

    serde::forward_to_deserialize_any! {
        char str string bytes byte_buf unit unit_struct seq tuple tuple_struct map struct identifier ignored_any
    }
}

#[cfg(fuzzing)]
pub mod fuzzing {
    use super::Params;
    use crate::InvalidField;
    use serde::Deserialize;

    pub fn pairs(query: &str) -> Option<Vec<(String, String)>> {
        let all = Params::of_query(query).ok()?.all;
        Some(all.into_iter().map(|(name, value)| (name.into_owned(), value.into_owned())).collect())
    }

    pub fn query<T: for<'de> Deserialize<'de>>(text: &str) -> Result<T, InvalidField> {
        Params::of_query(text)?.read()
    }

    pub fn form<T: for<'de> Deserialize<'de>>(text: &str) -> Result<T, InvalidField> {
        Params::of_form(text)?.read()
    }

    pub fn path<T: for<'de> Deserialize<'de>>(pattern: &str, path: &str) -> Result<T, InvalidField> {
        Params::of_path(pattern, path)?.read()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Deserialize, Debug, PartialEq)]
    #[serde(rename_all = "lowercase")]
    enum Order {
        Up,
        Down,
    }

    #[derive(Deserialize, Debug, PartialEq)]
    struct Page {
        limit: Option<u8>,
        #[serde(default)]
        after: i64,
        order: Order,
    }

    fn query<T: for<'de> Deserialize<'de>>(text: &str) -> Result<T, String> {
        let read = Params::of_query(text).and_then(Params::read);
        read.map_err(|it| format!("{}: {}", it.field, it.message))
    }

    #[test]
    fn queries() {
        let page = |limit, after, order| Ok(Page { limit, after, order });
        assert_eq!(query("limit=5&order=up"), page(Some(5), 0, Order::Up));
        assert_eq!(query("&after=-3&&order=down&other=x"), page(None, -3, Order::Down));
        let error = |text| query::<Page>(text).unwrap_err();
        assert_eq!(error("order=left"), "order: is not one of the allowed values");
        assert_eq!(error("limit=256&order=up"), "limit: must be a whole number in range");
        assert_eq!(error("limit=%2B5&order=up"), "limit: must be a whole number in range");
        assert_eq!(error("limit=&order=up"), "limit: must be a whole number in range");
        assert_eq!(error("limit=1"), "order: is required");
        assert_eq!(error("order=up&order=up"), "order: is given twice");
        assert_eq!(error("order=%zz"), "order: is not valid");
        assert_eq!(error("order=%00"), "order: is not valid");
        assert_eq!(error("order=%ff"), "order: is not valid");

        let map: BTreeMap<String, String> = query("a=1+2&b=%2B%2F&caf%C3%A9").unwrap();
        let wanted = [("a", "1 2"), ("b", "+/"), ("caf\u{e9}", "")].map(|(k, v)| (k.to_string(), v.to_string()));
        assert_eq!(map, BTreeMap::from(wanted));
    }

    #[test]
    fn paths() {
        fn path<T: for<'de> Deserialize<'de>>(path: &str) -> Result<T, String> {
            let read = Params::of_path("/users/:id/posts/:post", path).and_then(Params::read);
            read.map_err(|it| format!("{}: {}", it.field, it.message))
        }
        #[derive(Deserialize, Debug, PartialEq)]
        struct Post {
            post: String,
            id: u64,
        }
        assert_eq!(path("/users/7/posts/a%20b"), Ok((7u32, "a b".to_string())));
        assert_eq!(path("/users/7/posts/x"), Ok(Post { post: "x".to_string(), id: 7 }));
        assert_eq!(path("/users/7/posts/8"), Ok(vec![7u32, 8]));
        assert_eq!(path::<Post>("/users/x/posts/y").unwrap_err(), "id: must be a whole number in range");
        assert_eq!(path::<(u32, u32)>("/users/1/posts/y").unwrap_err(), "post: must be a whole number in range");
        // A slash cannot hide in a parameter.
        assert_eq!(path::<Post>("/users/1/posts/a%2Fb").unwrap_err(), "post: is not valid");
        assert_eq!(path::<u32>("/users/1/posts/2").unwrap_err(), ": needs exactly one value");
        let one = Params::of_path("/:id", "/12").and_then(Params::read::<u64>);
        assert_eq!(one, Ok(12));
    }

    /// Only a browser with a form leaves out and shortens like this.
    #[test]
    fn a_query_is_no_form() {
        #[derive(Deserialize, Debug, PartialEq)]
        struct Search {
            count: Option<u8>,
            #[serde(default)]
            all: bool,
        }
        let form = |text| Params::of_form(text).and_then(Params::read::<Search>);
        let query = |text| Params::of_query(text).and_then(Params::read::<Search>);
        assert_eq!(form("count=&all=on").unwrap(), Search { count: None, all: true });
        assert_eq!(query("count=1&all=true").unwrap(), Search { count: Some(1), all: true });
        assert_eq!(query("count=").unwrap_err().field, "count");
        assert_eq!(query("all=on").unwrap_err().field, "all");
    }
}
