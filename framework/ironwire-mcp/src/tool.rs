//! One tool: what a model gets to know about it, and who can call it.

use crate::ToolHandler;
use ironwire_web::{AppError, Request};
use jsonschema::{Draft, Validator};
use serde_json::{Value, json};
use std::fmt::{self, Write};
use std::pin::Pin;
use std::sync::Arc;

type Answer = Pin<Box<dyn Future<Output = Result<Value, AppError>> + Send>>;
type Run<S> = Arc<dyn Fn(Request, S) -> Answer + Send + Sync>;

/// A handler that a model can call, by its name.
///
/// The description is all that the model knows about it: say what it does, when to use it and what it does not do.
pub struct Tool<S> {
    pub(crate) name: String,
    title: Option<String>,
    description: String,
    input: Value,
    arguments: Validator,
    pub(crate) changes: bool,
    only_adds: bool,
    pub(crate) role: Option<String>,
    pub(crate) scope: Option<String>,
    pub(crate) run: Run<S>,
}

impl<S> fmt::Debug for Tool<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = f.debug_struct("Tool");
        out.field("name", &self.name).field("changes", &self.changes);
        out.field("role", &self.role).field("scope", &self.scope).finish_non_exhaustive()
    }
}

impl<S: Clone + Send + Sync + 'static> Tool<S> {
    /// A tool that changes nothing. Nobody checks that it does not: a client can believe it, and not ask its user.
    ///
    /// # Panics
    ///
    /// If the name does not have 1 to 128 letters, digits, `_`, `-` and `.`, the description is empty, or the argument is
    /// not an object.
    pub fn read<A: 'static, H: ToolHandler<A, S>>(name: &str, description: &str, handler: H) -> Tool<S> {
        Tool::new(name, description, handler, false)
    }

    /// A tool that changes something, or sends something to somebody. **It is not there** unless
    /// `McpConfig::allow_changes` says so.
    ///
    /// A client should ask its user before it calls one, and a model can call it twice.
    ///
    /// # Panics
    ///
    /// As `read` does.
    pub fn change<A: 'static, H: ToolHandler<A, S>>(name: &str, description: &str, handler: H) -> Tool<S> {
        Tool::new(name, description, handler, true)
    }

    fn new<A: 'static, H: ToolHandler<A, S>>(name: &str, description: &str, handler: H, changes: bool) -> Tool<S> {
        let is_plain = |it: u8| it.is_ascii_alphanumeric() || matches!(it, b'_' | b'-' | b'.');
        assert!((1..=128).contains(&name.len()) && name.bytes().all(is_plain), "{name:?} cannot be the name of a tool");
        assert!(!description.trim().is_empty(), "the tool {name} has no description, so no model knows when to use it");
        let input = input_of(H::schema().map(Value::from), name);
        let arguments = jsonschema::options().with_draft(Draft::Draft202012).build(&input);
        let arguments =
            arguments.unwrap_or_else(|it| panic!("the arguments of the tool {name} have no valid schema: {it}"));
        let handler = Arc::new(handler);
        let run: Run<S> = Arc::new(move |request, state| {
            let handler = handler.clone();
            Box::pin(async move { handler.call(request, &state).await })
        });
        Tool {
            name: name.into(),
            title: None,
            description: description.into(),
            input,
            arguments,
            changes,
            only_adds: false,
            role: None,
            scope: None,
            run,
        }
    }

    /// A name for people.
    pub fn title(mut self, text: &str) -> Tool<S> {
        self.title = Some(text.into());
        self
    }

    /// Only for users with this role. For others there is no such tool.
    pub fn role(mut self, name: &str) -> Tool<S> {
        self.role = Some(name.into());
        self
    }

    /// Only with an access token that has this scope. A client that has a token without it learns which one it lacks, and
    /// can ask its user for it.
    pub fn scope(mut self, name: &str) -> Tool<S> {
        self.scope = Some(name.into());
        self
    }

    /// For one that changes something, but takes nothing away and writes over nothing. It is a hint for the client.
    pub fn only_adds(mut self) -> Tool<S> {
        self.only_adds = true;
        self
    }
}

impl<S> Tool<S> {
    /// As it is in `tools/list`.
    pub(crate) fn describe(&self) -> Value {
        let mut hints = json!({ "readOnlyHint": !self.changes });
        if self.changes {
            hints["destructiveHint"] = json!(!self.only_adds);
        }
        let mut tool = json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": self.input,
            "annotations": hints,
        });
        if let Some(title) = &self.title {
            tool["title"] = json!(title);
        }
        tool
    }

    /// What is wrong with the arguments, for the model, which can try again. It has no value in it: they can be long.
    pub(crate) fn check(&self, arguments: &Value) -> Result<(), String> {
        const MOST: usize = 8;
        let mut errors = self.arguments.iter_errors(arguments).peekable();
        if errors.peek().is_none() {
            return Ok(());
        }
        let mut text = "The arguments are not valid.".to_string();
        for error in errors.take(MOST) {
            let mut line = format!("\n{}: {}", error.instance_path(), error.masked());
            if let Some((end, _)) = line.char_indices().nth(300) {
                line.truncate(end);
            }
            let _ = text.write_str(&line);
        }
        Err(text)
    }
}

/// The schema as a client gets it: an object, and nothing in it that nobody reads.
fn input_of(schema: Option<Value>, name: &str) -> Value {
    let Some(mut schema) = schema else { return json!({ "type": "object", "additionalProperties": false }) };
    assert!(schema["type"] == "object", "the argument of the tool {name} has to be a struct with named fields");
    // A client would send such an argument in a header too, and a server has to compare the two, which this one does not.
    let has_headers = schema.to_string().contains("\"x-mcp-header\"");
    assert!(!has_headers, "the tool {name} wants an argument in a header (x-mcp-header), which is not supported");
    // The model would not hear that it wrote a name wrong. With one of the others, more fields can be somewhere else.
    let elsewhere = ["$ref", "allOf", "anyOf", "oneOf", "if", "additionalProperties", "unevaluatedProperties"];
    if elsewhere.iter().all(|it| schema.get(it).is_none()) {
        schema["additionalProperties"] = json!(false);
    }
    schema
}
