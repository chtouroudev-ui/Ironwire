//! What the types of a handler say about it.

use ironwire_web::{
    AppError, Body, Bytes, HeaderMap, Json, Method, Path, PeerAddr, Query, Request, RequestId, Response, State,
    StatusCode, Uri, Valid,
};
use schemars::{JsonSchema, SchemaGenerator};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::convert::Infallible;

/// An argument of a handler, for the document. An application can do it for its own.
pub trait DescribeArgument {
    fn describe(operation: &mut Operation<'_>);
}

/// A result of a handler, for the document.
pub trait DescribeAnswer {
    fn describe(operation: &mut Operation<'_>);
}

/// An answer: the type of its body and the schema of that.
#[derive(Clone)]
pub(crate) struct Content(pub &'static str, pub Value);

/// What is known about a handler so far.
pub struct Operation<'a> {
    pub(crate) route: String,
    /// The names of its parameters, in their order.
    pub(crate) names: Vec<String>,
    /// For what a client sends, and for what it gets: `serde` can read and write a
    /// type in two ways.
    pub(crate) input: &'a mut SchemaGenerator,
    pub(crate) output: &'a mut SchemaGenerator,
    pub(crate) parameters: Vec<Value>,
    pub(crate) body: Option<Value>,
    /// Those with a status that the type says.
    pub(crate) answers: Vec<(StatusCode, Option<Content>)>,
    /// Those that can have any.
    pub(crate) open: Vec<Option<Content>>,
    pub(crate) errors: BTreeMap<u16, String>,
    pub(crate) security: Vec<(String, Vec<String>)>,
}

impl Operation<'_> {
    /// It reads this header.
    pub fn header<T: JsonSchema>(&mut self, name: &str, is_required: bool) {
        let schema = self.input.subschema_for::<T>();
        self.parameters.push(json!({ "name": name, "in": "header", "required": is_required, "schema": schema }));
    }

    /// It answers with an error of this status.
    pub fn error(&mut self, status: StatusCode, when: &str) {
        self.errors.entry(status.as_u16()).or_insert_with(|| when.to_string());
    }

    /// It needs what `Info::security` describes by this name.
    pub fn secured(&mut self, scheme: &str) {
        self.security.push((scheme.to_string(), Vec::new()));
    }

    fn takes(&mut self, kind: &str, schema: Value) {
        self.body = Some(json!({ "required": true, "content": { kind: { "schema": schema } } }));
        self.error(StatusCode::BAD_REQUEST, "The request cannot be read.");
        self.error(StatusCode::PAYLOAD_TOO_LARGE, "The body is too long.");
    }

    fn gives<T: DescribeAnswer>(&mut self, change: impl FnOnce(&mut Self, Vec<Option<Content>>)) {
        let (answers, open) = (std::mem::take(&mut self.answers), std::mem::take(&mut self.open));
        T::describe(self);
        let mut new: Vec<_> = std::mem::replace(&mut self.answers, answers).into_iter().map(|it| it.1).collect();
        new.extend(std::mem::replace(&mut self.open, open));
        change(self, new);
    }
}

/// A schema for one parameter: it is there or not, and never `null`.
fn parameter(name: &str, place: &str, is_required: bool, mut schema: Value) -> Value {
    if let Some(Value::Array(kinds)) = schema.get_mut("type") {
        kinds.retain(|it| it != "null");
        if let [only] = &kinds[..] {
            schema["type"] = only.clone();
        }
    }
    let mut all = json!({ "name": name, "in": place, "required": is_required });
    if let Some(text) = schema.as_object_mut().and_then(|it| it.remove("description")) {
        all["description"] = text;
    }
    all["schema"] = schema;
    all
}

fn fields(schema: &mut Value) -> Option<Map<String, Value>> {
    match schema.get_mut("properties")?.take() {
        Value::Object(it) => Some(it),
        _ => None,
    }
}

impl<T: JsonSchema> DescribeArgument for Path<T> {
    fn describe(operation: &mut Operation<'_>) {
        let mut schema = T::json_schema(operation.input).to_value();
        let names = operation.names.clone();
        let each: Vec<Value> = if let Some(mut fields) = fields(&mut schema) {
            let found = names.iter().map(|it| fields.remove(it)).collect::<Option<Vec<_>>>();
            let found = found.filter(|_| fields.is_empty());
            found.unwrap_or_else(|| panic!("the fields of `Path` for {} are not its parameters", operation.route))
        } else if let Some(Value::Array(items)) = schema.get_mut("prefixItems") {
            std::mem::take(items)
        } else {
            vec![schema]
        };
        assert!(each.len() == names.len(), "`Path` for {} takes another number of parameters", operation.route);
        let all = names.iter().zip(each).map(|(name, schema)| parameter(name, "path", true, schema));
        operation.parameters.extend(all);
        operation.error(StatusCode::BAD_REQUEST, "The request cannot be read.");
    }
}

impl<T: JsonSchema> DescribeArgument for Query<T> {
    fn describe(operation: &mut Operation<'_>) {
        let mut schema = T::json_schema(operation.input).to_value();
        let required = schema.get("required").cloned().unwrap_or_default();
        let is_required = |name: &str| required.as_array().is_some_and(|it| it.iter().any(|it| it == name));
        match fields(&mut schema) {
            Some(fields) => {
                let all = fields.into_iter().map(|(name, it)| parameter(&name, "query", is_required(&name), it));
                operation.parameters.extend(all);
            }
            // A map: each of its entries is a parameter.
            None => operation.parameters.push(json!({
                "name": "query", "in": "query", "style": "form", "explode": true, "schema": schema,
            })),
        }
        operation.error(StatusCode::BAD_REQUEST, "The request cannot be read.");
    }
}

impl<T: JsonSchema> DescribeArgument for Json<T> {
    fn describe(operation: &mut Operation<'_>) {
        let schema = operation.input.subschema_for::<T>().to_value();
        operation.takes("application/json", schema);
        operation.error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "The body is not said to be JSON.");
        operation.error(StatusCode::UNPROCESSABLE_ENTITY, "Some fields are not valid.");
    }
}

impl<E: DescribeArgument> DescribeArgument for Valid<E> {
    fn describe(operation: &mut Operation<'_>) {
        E::describe(operation);
        operation.error(StatusCode::UNPROCESSABLE_ENTITY, "Some fields are not valid.");
    }
}

impl DescribeArgument for String {
    fn describe(operation: &mut Operation<'_>) {
        operation.takes("text/plain", json!({ "type": "string" }));
    }
}

impl DescribeArgument for Bytes {
    fn describe(operation: &mut Operation<'_>) {
        operation.takes("*/*", json!({}));
    }
}

impl DescribeArgument for Request {
    fn describe(operation: &mut Operation<'_>) {
        operation.body = Some(json!({ "required": false, "content": { "*/*": {} } }));
    }
}

/// Its handler gets the error of `T`, and can do without it.
impl<T: DescribeArgument, E> DescribeArgument for Result<T, E> {
    fn describe(operation: &mut Operation<'_>) {
        let errors = operation.errors.clone();
        T::describe(operation);
        operation.errors = errors;
    }
}

macro_rules! nothing {
    ($($(#[$attribute:meta])* $($type:ident)::+)*) => {$(
        /// A client does not have to know about it.
        $(#[$attribute])*
        impl DescribeArgument for $($type)::+ {
            fn describe(_: &mut Operation<'_>) {}
        }
    )*};
}

nothing! { Method Uri HeaderMap RequestId PeerAddr #[cfg(feature = "client")] ironwire_client::Caller }

/// A client does not have to know about it.
impl<T> DescribeArgument for State<T> {
    fn describe(_: &mut Operation<'_>) {}
}

/// `Info::security` can say more about `user`; without it, it is a bearer token.
#[cfg(feature = "security")]
impl DescribeArgument for ironwire_security::AuthUser {
    fn describe(operation: &mut Operation<'_>) {
        operation.secured("user");
        operation.error(StatusCode::UNAUTHORIZED, "Nobody is signed in.");
    }
}

impl DescribeAnswer for () {
    fn describe(operation: &mut Operation<'_>) {
        operation.answers.push((StatusCode::OK, None));
    }
}

impl DescribeAnswer for StatusCode {
    fn describe(operation: &mut Operation<'_>) {
        operation.open.push(None);
    }
}

impl<T: JsonSchema> DescribeAnswer for Json<T> {
    fn describe(operation: &mut Operation<'_>) {
        let schema = operation.output.subschema_for::<T>().to_value();
        operation.answers.push((StatusCode::OK, Some(Content("application/json", schema))));
    }
}

macro_rules! content {
    ($($type:ty => $kind:literal $schema:tt)*) => {$(
        impl DescribeAnswer for $type {
            fn describe(operation: &mut Operation<'_>) {
                operation.answers.push((StatusCode::OK, Some(Content($kind, json!($schema)))));
            }
        }
    )*};
}

content! {
    &'static str => "text/plain" { "type": "string" }
    String => "text/plain" { "type": "string" }
    Bytes => "application/octet-stream" {}
    Vec<u8> => "application/octet-stream" {}
    Body => "*/*" {}
}

/// Anything, with any status.
impl DescribeAnswer for Response {
    fn describe(operation: &mut Operation<'_>) {
        operation.open.push(Some(Content("*/*", json!({}))));
    }
}

/// Every handler can answer with one, so it is there anyway.
impl DescribeAnswer for AppError {
    fn describe(_: &mut Operation<'_>) {}
}

impl DescribeAnswer for Infallible {
    fn describe(_: &mut Operation<'_>) {}
}

impl<T: DescribeAnswer, E: DescribeAnswer> DescribeAnswer for Result<T, E> {
    fn describe(operation: &mut Operation<'_>) {
        T::describe(operation);
        E::describe(operation);
    }
}

impl<T: DescribeAnswer> DescribeAnswer for (StatusCode, T) {
    fn describe(operation: &mut Operation<'_>) {
        operation.gives::<T>(|it, new| it.open.extend(new));
    }
}

impl<T: DescribeAnswer> DescribeAnswer for (HeaderMap, T) {
    fn describe(operation: &mut Operation<'_>) {
        T::describe(operation);
    }
}

impl<K, V, T: DescribeAnswer, const N: usize> DescribeAnswer for ([(K, V); N], T) {
    fn describe(operation: &mut Operation<'_>) {
        T::describe(operation);
    }
}

impl<H, T> DescribeAnswer for (StatusCode, H, T)
where
    (H, T): DescribeAnswer,
{
    fn describe(operation: &mut Operation<'_>) {
        operation.gives::<(H, T)>(|it, new| it.open.extend(new));
    }
}
