//! Messages of JSON-RPC 2.0, as the Streamable HTTP transport of MCP has them: one in each request.
//!
//! Version 2026-07-28 has no sessions: each request says all that there is to know, and says some of it twice, in its
//! headers and in its body, which have to agree. The two versions before it begin with `initialize`. A server without
//! sessions can answer those too, since nothing here depends on what came before.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use ironwire_web::Response;
use serde_json::{Map, Value, json};

/// The versions of the protocol that this speaks, the newest first.
pub const VERSIONS: [&str; 3] = [MODERN, "2025-11-25", "2025-06-18"];
const MODERN: &str = "2026-07-28";
const META: &str = "io.modelcontextprotocol/";

pub(crate) const NOT_JSON: i32 = -32700;
pub(crate) const INVALID_REQUEST: i32 = -32600;
pub(crate) const UNKNOWN_METHOD: i32 = -32601;
pub(crate) const INVALID_PARAMS: i32 = -32602;
const HEADER_MISMATCH: i32 = -32020;
const UNSUPPORTED_VERSION: i32 = -32022;

/// What a client asks for.
#[derive(Debug)]
pub(crate) struct Call {
    pub id: Value,
    pub method: String,
    pub params: Map<String, Value>,
    /// Whether it is of version 2026-07-28.
    pub is_modern: bool,
}

#[derive(Debug)]
pub(crate) enum Message {
    Call(Call),
    /// Nobody waits for an answer.
    Notification,
}

/// An error of the protocol. That of a tool is a result.
#[derive(Debug)]
pub(crate) struct Refused {
    pub status: StatusCode,
    code: i32,
    message: String,
    id: Option<Value>,
    data: Option<Value>,
}

impl Refused {
    pub fn new(status: StatusCode, code: i32, message: impl Into<String>) -> Refused {
        Refused { status, code, message: message.into(), id: None, data: None }
    }

    pub fn to(mut self, id: &Value) -> Refused {
        self.id = Some(id.clone());
        self
    }

    pub fn into_response(self) -> Response {
        let mut error = json!({ "code": self.code, "message": self.message });
        if let Some(data) = self.data {
            error["data"] = data;
        }
        let mut message = json!({ "jsonrpc": "2.0", "error": error });
        // Without one, nobody could read which request it is about.
        if let Some(id) = self.id {
            message["id"] = id;
        }
        answer(self.status, &message)
    }
}

pub(crate) fn answer(status: StatusCode, message: &Value) -> Response {
    let mut response = Response::new(message.to_string().into());
    *response.status_mut() = status;
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

fn bad(code: i32, message: impl Into<String>) -> Refused {
    Refused::new(StatusCode::BAD_REQUEST, code, message)
}

/// The text of a header that has to be there once.
fn field<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, Refused> {
    let mut all = headers.get_all(name).iter();
    let Some(first) = all.next() else { return Ok(None) };
    match (first.to_str(), all.next()) {
        (Ok(text), None) => Ok(Some(text)),
        _ => Err(bad(HEADER_MISMATCH, format!("Header mismatch: {name} is there twice, or is not ASCII"))),
    }
}

/// A header that has to say the same as the body. It can be missing if the version does not know it.
fn same(headers: &HeaderMap, name: &str, body: &str, is_modern: bool) -> Result<(), Refused> {
    let Some(text) = field(headers, name)? else {
        let missing = || bad(HEADER_MISMATCH, format!("Header mismatch: {name} is missing"));
        return if is_modern { Err(missing()) } else { Ok(()) };
    };
    // A value that no header can hold is written in another way.
    let decoded = match text.strip_prefix("=?base64?").and_then(|it| it.strip_suffix("?=")) {
        Some(encoded) => STANDARD.decode(encoded).ok().and_then(|it| String::from_utf8(it).ok()),
        None => Some(text.to_string()),
    };
    if decoded.as_deref() == Some(body) {
        return Ok(());
    }
    Err(bad(HEADER_MISMATCH, format!("Header mismatch: {name} is not what the body says")))
}

/// Reads a request.
pub(crate) fn read(headers: &HeaderMap, body: &[u8]) -> Result<Message, Refused> {
    let message: Value = serde_json::from_slice(body).map_err(|_| bad(NOT_JSON, "The body is not valid JSON"))?;
    let Value::Object(mut message) = message else {
        return Err(bad(INVALID_REQUEST, "The body has to be one JSON-RPC message, not several"));
    };
    let invalid = |why| bad(INVALID_REQUEST, why);
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(invalid("This is not JSON-RPC 2.0"));
    }
    let Some(Value::String(method)) = message.remove("method") else {
        return Err(invalid("The message has no method, and nobody here has asked a client for anything"));
    };
    let id = match message.remove("id") {
        None => return Ok(Message::Notification),
        Some(id) if id.is_string() || id.is_i64() || id.is_u64() => id,
        Some(_) => return Err(invalid("The id has to be a string or an integer")),
    };
    let params = match message.remove("params") {
        None => Map::new(),
        Some(Value::Object(params)) => params,
        Some(_) => return Err(bad(INVALID_PARAMS, "The params have to be an object").to(&id)),
    };
    let is_modern = version(headers, &method, &params).map_err(|it| it.to(&id))?;
    Ok(Message::Call(Call { id, method, params, is_modern }))
}

/// Which version it is of, and whether it has what that one asks for.
fn version(headers: &HeaderMap, method: &str, params: &Map<String, Value>) -> Result<bool, Refused> {
    const VERSION: &str = "MCP-Protocol-Version";
    let meta = params.get("_meta").and_then(Value::as_object);
    let meta = |name: &str| meta.and_then(|it| it.get(&format!("{META}{name}")));
    let inside = meta("protocolVersion");
    // The older versions agree on one here, so there is nothing in the header yet.
    if method == "initialize" && inside.is_none() {
        return same(headers, "Mcp-Method", method, false).map(|()| false);
    }
    let Some(outside) = field(headers, VERSION)? else {
        return Err(bad(
            HEADER_MISMATCH,
            format!("Header mismatch: {VERSION} is missing. This server speaks {}", VERSIONS.join(", ")),
        ));
    };
    if inside.is_some_and(|it| it.as_str() != Some(outside)) {
        return Err(bad(HEADER_MISMATCH, format!("Header mismatch: {VERSION} is not what the body says")));
    }
    if !VERSIONS.contains(&outside) {
        let mut error = bad(UNSUPPORTED_VERSION, "Unsupported protocol version");
        error.data = Some(json!({ "supported": VERSIONS, "requested": outside }));
        return Err(error);
    }
    let is_modern = outside == MODERN;
    // An older version has none, but whoever is in front of this could believe them.
    same(headers, "Mcp-Method", method, is_modern)?;
    if !is_modern {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        return same(headers, "Mcp-Name", name, false).map(|()| false);
    }
    if inside.is_none() || !meta("clientCapabilities").is_some_and(Value::is_object) {
        return Err(bad(INVALID_PARAMS, format!("_meta needs {META}protocolVersion and {META}clientCapabilities")));
    }
    if method == "tools/call" {
        let name = params.get("name").and_then(Value::as_str);
        same(headers, "Mcp-Name", name.ok_or_else(|| bad(INVALID_PARAMS, "The call has no name of a tool"))?, true)?;
    }
    Ok(true)
}

/// The version for a client that begins with `initialize`: the one that it wants, or else the newest that has it.
pub(crate) fn agree(params: &Map<String, Value>) -> &'static str {
    let wanted = params.get("protocolVersion").and_then(Value::as_str);
    VERSIONS[1..].iter().find(|it| Some(**it) == wanted).unwrap_or(&VERSIONS[1])
}
