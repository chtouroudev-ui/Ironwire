//! The document, as JSON.

use crate::api::{Described, Expected, Mismatches};
use crate::describe::{Content, Operation};
use crate::page;
use ironwire_web::{Bytes, Router, StatusCode, get};
use schemars::generate::SchemaSettings;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, PoisonError};

const SCHEMAS: &str = "#/components/schemas/";
/// The schema of an `AppError`.
const PROBLEM: &str = "Problem";

/// What a document says about the whole application.
#[derive(Clone, Debug)]
pub struct Info {
    info: Value,
    servers: Vec<Value>,
    security: Map<String, Value>,
    error: Option<(String, Value)>,
}

impl Info {
    /// `version` is that of the API, not of OpenAPI.
    pub fn new(title: &str, version: &str) -> Info {
        let info = json!({ "title": title, "version": version });
        Info { info, servers: Vec::new(), security: Map::new(), error: None }
    }

    /// What it is for. It can be CommonMark.
    pub fn description(mut self, text: &str) -> Info {
        self.info["description"] = text.into();
        self
    }

    /// Where it is, such as `https://api.example.com`. Without one, it is where the
    /// document came from.
    pub fn server(mut self, url: &str) -> Info {
        self.servers.push(json!({ "url": url }));
        self
    }

    /// Describes a way to sign in, as a Security Scheme Object of OpenAPI, for
    /// `Methods::secured`. A name without one is a bearer token.
    pub fn security(mut self, name: &str, scheme: Value) -> Info {
        self.security.insert(name.to_string(), scheme);
        self
    }

    /// What errors look like, for an application with `Router::on_error`: the type of
    /// the body, and its schema.
    pub fn errors(mut self, content_type: &str, schema: Value) -> Info {
        self.error = Some((content_type.to_string(), schema));
        self
    }
}

/// The document of an `Api`.
#[derive(Clone, Debug)]
pub struct Document {
    json: Arc<Value>,
    mismatches: Mismatches,
}

impl Document {
    /// OpenAPI 3.1. A test can compare it to a file, to see each change of the API.
    pub fn json(&self) -> &Value {
        &self.json
    }

    /// The answers without an error since the start whose status is not in the
    /// document. At the end of a test, there should be none.
    pub fn mismatches(&self) -> Vec<String> {
        self.mismatches.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect()
    }

    /// A route that answers with the document, for `Router::merge`. Who may see it is
    /// up to you: put a `route_layer` around it, or do not add it.
    pub fn json_route<S: Clone + Send + Sync + 'static>(&self, pattern: &str) -> Router<S> {
        let body = Bytes::from(self.json.to_string());
        route(pattern, [("content-type", "application/json"), ("x-content-type-options", "nosniff")], body)
    }

    /// A route that answers with a page to read. It has no script, and loads nothing.
    pub fn page_route<S: Clone + Send + Sync + 'static>(&self, pattern: &str) -> Router<S> {
        let headers = [
            ("content-type", "text/html; charset=utf-8"),
            ("x-content-type-options", "nosniff"),
            ("content-security-policy", page::POLICY),
        ];
        route(pattern, headers, Bytes::from(page::page(&self.json)))
    }
}

fn route<S: Clone + Send + Sync + 'static, const N: usize>(
    pattern: &str,
    headers: [(&'static str, &'static str); N],
    body: Bytes,
) -> Router<S> {
    Router::new().route(pattern, get(move || std::future::ready((headers, body.clone()))))
}

pub(crate) fn build(info: Info, all: Vec<Described>) -> Document {
    let new = |settings: SchemaSettings| {
        settings.with(|it| it.definitions_path = "/components/schemas".into()).into_generator()
    };
    let mut input = new(SchemaSettings::draft2020_12().for_deserialize());
    let mut output = new(SchemaSettings::draft2020_12().for_serialize());
    let mismatches = Mismatches::default();

    let (error_type, error_schema) = info
        .error
        .unwrap_or_else(|| ("application/problem+json".to_string(), json!({ "$ref": format!("{SCHEMAS}{PROBLEM}") })));
    let error = |when: &str| json!({ "description": when, "content": { &error_type: { "schema": error_schema } } });

    let mut schemes = info.security;
    let mut operations = Vec::new();
    for it in all {
        let route = format!("{} {}", it.method, it.pattern);
        let names = it.pattern.split('/').filter_map(|it| it.strip_prefix(':')).map(str::to_string).collect();
        let mut operation = Operation {
            route: route.clone(),
            names,
            input: &mut input,
            output: &mut output,
            parameters: Vec::new(),
            body: None,
            answers: Vec::new(),
            open: Vec::new(),
            errors: BTreeMap::new(),
            security: Vec::new(),
        };
        (it.describe)(&mut operation);

        // A handler may leave them alone, but a document has to have them.
        for name in &operation.names {
            if !operation.parameters.iter().any(|it| it["in"] == "path" && it["name"] == **name) {
                let any = json!({ "name": name, "in": "path", "required": true, "schema": { "type": "string" } });
                operation.parameters.push(any);
            }
        }
        let has = !it.notes.statuses.is_empty();
        assert!(operation.open.is_empty() || has, "{route}: its handler chooses the status; say which, with `status`");
        assert!(
            !operation.open.is_empty() || !has,
            "{route}: its handler cannot choose the `status` that is said here"
        );
        for content in std::mem::take(&mut operation.open) {
            operation.answers.extend(it.notes.statuses.iter().map(|status| (*status, content.clone())));
        }

        let mut responses = Map::new();
        for (status, content) in &operation.answers {
            let words = status.canonical_reason().unwrap_or("An answer");
            let answer = responses.entry(status.as_str()).or_insert_with(|| json!({ "description": words }));
            if let Some(Content(kind, schema)) = content {
                answer["content"][*kind] = json!({ "schema": schema });
            }
        }
        for (status, when) in it.notes.errors {
            operation.errors.insert(status.as_u16(), when);
        }
        for (status, when) in &operation.errors {
            responses.insert(status.to_string(), error(when));
        }
        responses.insert("default".to_string(), error("Another error."));

        let mut value = json!({ "operationId": id(it.method.as_str(), &it.pattern), "responses": responses });
        if let Some(text) = it.notes.summary {
            value["summary"] = text.into();
        }
        if let Some(text) = it.notes.description {
            value["description"] = text.into();
        }
        if !it.notes.tags.is_empty() {
            value["tags"] = it.notes.tags.into();
        }
        if !operation.parameters.is_empty() {
            value["parameters"] = operation.parameters.into();
        }
        if let Some(body) = operation.body {
            value["requestBody"] = body;
        }
        // All of them are needed, so they are one requirement.
        let needed: BTreeMap<_, _> = operation.security.into_iter().chain(it.notes.security).collect();
        if !needed.is_empty() {
            for name in needed.keys() {
                schemes.entry(name.clone()).or_insert_with(|| json!({ "type": "http", "scheme": "bearer" }));
            }
            value["security"] = json!([needed]);
        }
        let statuses = operation.answers.iter().map(|it| it.0).collect::<Vec<StatusCode>>();
        let _ = it.expected.set(Expected { route, statuses, mismatches: mismatches.clone() });
        operations.push((it.method.as_str().to_ascii_lowercase(), it.pattern, value));
    }

    let mut schemas = input.take_definitions(true);
    let renamed = renamed(&schemas, output.take_definitions(true));
    let new_name = |name: &str| renamed.names.get(name).cloned().unwrap_or_else(|| name.to_string());
    for (_, _, value) in &mut operations {
        rename(&mut value["responses"], &new_name);
    }
    schemas.extend(renamed.schemas);
    if error_schema == json!({ "$ref": format!("{SCHEMAS}{PROBLEM}") }) {
        assert!(!schemas.contains_key(PROBLEM), "`{PROBLEM}` is the schema of errors; give yours another name");
        schemas.insert(PROBLEM.to_string(), problem());
    }

    let mut paths: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    let mut shapes: BTreeMap<String, String> = BTreeMap::new();
    for (method, pattern, value) in operations {
        let segments = |each: fn(&str) -> String| {
            let all = pattern.split('/').map(|it| it.strip_prefix(':').map_or_else(|| it.to_string(), each));
            all.collect::<Vec<_>>().join("/")
        };
        let path = segments(|name| format!("{{{name}}}"));
        let first = shapes.entry(segments(|_| "{}".to_string())).or_insert_with(|| path.clone());
        assert!(*first == path, "{first} and {path} are the same path: give its parameters the same names");
        paths.entry(path).or_default().insert(method, value);
    }

    let mut json = json!({
        "openapi": "3.1.0",
        "info": info.info,
        "paths": paths,
        "components": { "schemas": schemas },
    });
    if !info.servers.is_empty() {
        json["servers"] = info.servers.into();
    }
    if !schemes.is_empty() {
        json["components"]["securitySchemes"] = schemes.into();
    }
    Document { json: Arc::new(json), mismatches }
}

/// `getItemsById` for `GET /items/:id`. A name that comes twice would break who
/// makes a client from it, so characters that go away leave a trace.
fn id(method: &str, pattern: &str) -> String {
    let mut id = method.to_ascii_lowercase();
    for segment in pattern.split('/').filter(|it| !it.is_empty()) {
        let name = segment.strip_prefix(':');
        id.push_str(if name.is_some() { "By" } else { "" });
        let mut is_first = true;
        for letter in name.unwrap_or(segment).chars() {
            match letter {
                'a'..='z' if is_first => id.push(letter.to_ascii_uppercase()),
                'a'..='z' | 'A'..='Z' | '0'..='9' => id.push(letter),
                _ => id.push('_'),
            }
            is_first = false;
        }
    }
    id
}

struct Renamed {
    schemas: Map<String, Value>,
    names: BTreeMap<String, String>,
}

/// The schemas of what a client gets. One that is not the same as that of what a
/// client sends, or that has such a one in it, gets another name.
fn renamed(input: &Map<String, Value>, output: Map<String, Value>) -> Renamed {
    let is_other = |name: &String, it: &Value| input.get(name).is_some_and(|other| other != it);
    let mut other: BTreeSet<String> =
        output.iter().filter(|(name, it)| is_other(name, it)).map(|it| it.0.clone()).collect();
    loop {
        let more = output.iter().filter(|(name, it)| {
            let mut found = false;
            references(it, &mut |to| found |= other.contains(to));
            found && input.contains_key(*name) && !other.contains(*name)
        });
        let more: Vec<String> = more.map(|it| it.0.clone()).collect();
        if more.is_empty() {
            break;
        }
        other.extend(more);
    }
    let mut names = BTreeMap::new();
    for name in other {
        let mut new = format!("{name}Output");
        while input.contains_key(&new) || output.contains_key(&new) {
            new.push('_');
        }
        names.insert(name, new);
    }
    let new_name = |name: &str| names.get(name).cloned().unwrap_or_else(|| name.to_string());
    let schemas = output.into_iter().map(|(name, mut it)| {
        rename(&mut it, &new_name);
        (new_name(&name), it)
    });
    Renamed { schemas: schemas.collect(), names }
}

fn references(value: &Value, found: &mut impl FnMut(&str)) {
    match value {
        Value::Object(all) => {
            for (key, value) in all {
                match value.as_str().and_then(|it| it.strip_prefix(SCHEMAS)) {
                    Some(name) if key == "$ref" => found(name),
                    _ => references(value, found),
                }
            }
        }
        Value::Array(all) => all.iter().for_each(|it| references(it, found)),
        _ => {}
    }
}

fn rename(value: &mut Value, new_name: &impl Fn(&str) -> String) {
    match value {
        Value::Object(all) => {
            for (key, value) in all {
                match value.as_str().and_then(|it| it.strip_prefix(SCHEMAS)) {
                    Some(name) if key == "$ref" => *value = format!("{SCHEMAS}{}", new_name(name)).into(),
                    _ => rename(value, new_name),
                }
            }
        }
        Value::Array(all) => all.iter_mut().for_each(|it| rename(it, new_name)),
        _ => {}
    }
}

/// How `AppError` is written.
fn problem() -> Value {
    json!({
        "type": "object",
        "description": "What went wrong (RFC 9457).",
        "required": ["type", "title", "status"],
        "properties": {
            "type": { "type": "string" },
            "title": { "type": "string" },
            "status": { "type": "integer" },
            "detail": { "type": "string" },
            "errors": {
                "type": "array",
                "description": "The fields that are not valid.",
                "items": {
                    "type": "object",
                    "required": ["field", "message"],
                    "properties": { "field": { "type": "string" }, "message": { "type": "string" } },
                },
            },
        },
    })
}
