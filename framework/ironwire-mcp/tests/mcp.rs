//! What a client gets, over HTTP, and that the official client understands it.

use ironwire_limits::Rate;
use ironwire_mcp::{Mcp, McpConfig, Tool};
use ironwire_security::testing::TestIssuer;
use ironwire_security::{Auth, AuthUser, MemoryStore, SessionConfig, Sessions};
use ironwire_test::{TestClient, TestResponse};
use ironwire_web::{
    App, AppError, Config, FromRef, HeaderMap, Invalid, Json, Request, Router, Server, State, Valid, Validate, post,
};
use ironwire_web::{FromRequest, Method, StatusCode};
use rmcp::model::{CallToolRequestParams, ProtocolVersion};
use rmcp::service::RunningService;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientLifecycleMode, ClientServiceExt, RoleClient};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::net::TcpListener;

#[derive(Clone)]
struct Desk {
    auth: Auth,
    added: Arc<AtomicU32>,
}

impl FromRef<Desk> for Auth {
    fn from_ref(desk: &Desk) -> Auth {
        desk.auth.clone()
    }
}

#[derive(Deserialize, JsonSchema)]
struct Search {
    #[schemars(length(min = 1, max = 5))]
    words: String,
    most: Option<u32>,
    #[allow(dead_code)]
    pages: Option<Vec<u8>>,
}

impl Validate for Search {
    fn validate(&self, invalid: &mut Invalid) {
        invalid.check(self.words != "bad", "words", "must be good");
    }
}

#[derive(Serialize)]
struct Found {
    text: String,
}

async fn search(user: AuthUser, Json(it): Json<Search>) -> Result<Json<Found>, AppError> {
    Ok(Json(Found { text: format!("{} {} {}", user.subject(), it.words, it.most.unwrap_or(0)) }))
}

async fn careful(Valid(Json(it)): Valid<Json<Search>>) -> Result<Json<String>, AppError> {
    Ok(Json(it.words))
}

async fn add(State(desk): State<Desk>) -> Result<Json<u32>, AppError> {
    Ok(Json(desk.added.fetch_add(1, Ordering::SeqCst) + 1))
}

async fn broken() -> Result<Json<()>, AppError> {
    Err(AppError::internal("secret of the database"))
}

/// Each has others in it, and all have a field with the same name.
#[derive(Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "lowercase")]
#[allow(dead_code)]
enum Which {
    And { args: Vec<Which> },
    Or { args: Vec<Which> },
    Not { args: Vec<Which> },
    Word { word: String },
}

#[derive(Deserialize, JsonSchema)]
#[allow(dead_code)]
struct Filter {
    filter: Which,
    most: Option<u32>,
}

async fn filter(Json(_): Json<Filter>) -> Result<Json<u32>, AppError> {
    Ok(Json(1))
}

async fn panics() -> Result<Json<()>, AppError> {
    panic!("secret of a panic")
}

async fn missing() -> Result<Json<()>, AppError> {
    Err(AppError::not_found().with_detail("There is no such note.").with_cause("secret of the cause"))
}

async fn slow(State(desk): State<Desk>) -> Result<Json<()>, AppError> {
    tokio::time::sleep(Duration::from_millis(400)).await;
    desk.added.fetch_add(1, Ordering::SeqCst);
    Ok(Json(()))
}

async fn long() -> Result<Json<String>, AppError> {
    Ok(Json("x".repeat(2000)))
}

/// What a tool of an application could try to see.
struct Headers(HeaderMap);

impl<S: Sync> FromRequest<S> for Headers {
    type Rejection = AppError;

    async fn from_request(request: &mut Request, _: &S) -> Result<Headers, AppError> {
        Ok(Headers(request.headers().clone()))
    }
}

impl<S: Sync> ironwire_mcp::ToolArgument<S> for Headers {}

async fn headers(Headers(all): Headers) -> Result<Json<Vec<String>>, AppError> {
    Ok(Json(all.keys().map(ToString::to_string).collect()))
}

const URL: &str = "https://notes.example/mcp";

fn config() -> McpConfig {
    McpConfig { allow_changes: true, max_result: 1000, ..McpConfig::new(URL, "https://id.example") }
}

fn app(auth: Auth, config: McpConfig) -> App {
    let mcp = Mcp::new("notes", "1.2", auth.clone(), config)
        .unwrap()
        .instructions("Search first.")
        .tool(Tool::read("search", "Finds notes.", search).title("Search"))
        .tool(Tool::read("careful", "Finds good notes.", careful))
        .tool(Tool::change("add", "Adds one.", add).only_adds())
        .tool(Tool::read("broken", "Fails.", broken))
        .tool(Tool::read("filter", "Finds some.", filter))
        .tool(Tool::read("missing", "Finds nothing.", missing))
        .tool(Tool::read("panics", "Panics.", panics))
        .tool(Tool::change("slow", "Takes its time.", slow))
        .tool(Tool::read("long", "Says much.", long))
        .tool(Tool::read("headers", "Shows headers.", headers))
        .tool(Tool::read("secret", "Only for admins.", missing).role("ADMIN").scope("notes:wipe"))
        .tool(Tool::read("scoped", "Needs a scope.", missing).scope("notes:read"));
    // The same function as a route.
    let router = Router::new().route("/search", post(search)).merge(mcp.routes());
    router.with_state(Desk { auth, added: Arc::default() })
}

struct Test {
    client: TestClient,
    issuer: TestIssuer,
    ada: String,
}

async fn start(config: McpConfig) -> Test {
    let issuer = TestIssuer::start().await;
    Test { client: TestClient::new(app(issuer.auth(), config)), ada: issuer.bearer("ada", &[]), issuer }
}

fn message(method: &str, mut params: Value) -> Value {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params })
}

impl Test {
    /// With other headers: an empty value takes one away.
    async fn send_with(&self, body: &Value, change: &[(&str, &str)]) -> TestResponse {
        let method = body["method"].as_str().unwrap_or("").to_string();
        let name = body["params"]["name"].as_str().unwrap_or("").to_string();
        let mut all = vec![
            ("Host", "notes.example"),
            ("Authorization", &self.ada),
            ("Content-Type", "application/json"),
            ("MCP-Protocol-Version", "2026-07-28"),
            ("Mcp-Method", &method),
            ("Mcp-Name", &name),
        ];
        for (name, value) in change {
            all.retain(|it| it.0 != *name);
            all.push((name, value));
        }
        let mut request = self.client.post("/mcp").body(body.to_string());
        for (name, value) in all.into_iter().filter(|it| !it.1.is_empty()) {
            request = request.header(name, value);
        }
        request.send().await
    }

    async fn result(&self, method: &str, params: Value) -> Value {
        let response = self.send_with(&message(method, params), &[]).await;
        assert_eq!(response.status(), 200, "{}", response.text());
        let mut all: Value = response.json();
        assert_eq!((&all["jsonrpc"], &all["id"]), (&json!("2.0"), &json!(7)));
        assert!(all.get("error").is_none(), "{all}");
        let result = all["result"].take();
        assert_eq!(result["resultType"], "complete");
        assert_eq!(result["_meta"]["io.modelcontextprotocol/serverInfo"], json!({ "name": "notes", "version": "1.2" }));
        result
    }

    async fn call(&self, name: &str, arguments: Value) -> Value {
        self.result("tools/call", json!({ "name": name, "arguments": arguments })).await
    }

    /// The text of an error that the model reads.
    async fn failure(&self, name: &str, arguments: Value) -> String {
        let result = self.call(name, arguments).await;
        assert_eq!(result["isError"], true, "{result}");
        assert!(result.get("structuredContent").is_none());
        result["content"][0]["text"].as_str().unwrap().to_string()
    }
}

fn code(response: &TestResponse) -> (u16, i64) {
    (response.status().as_u16(), response.json::<Value>()["error"]["code"].as_i64().unwrap_or(0))
}

#[tokio::test]
async fn it_says_what_there_is() {
    let test = start(config()).await;
    let about = test.result("server/discover", json!({})).await;
    assert_eq!(about["supportedVersions"], json!(["2026-07-28", "2025-11-25", "2025-06-18"]));
    assert_eq!((&about["capabilities"], &about["instructions"]), (&json!({ "tools": {} }), &json!("Search first.")));
    let list = test.result("tools/list", json!({})).await;
    assert_eq!((&list["cacheScope"], &list["ttlMs"]), (&json!("private"), &json!(60_000)));
    let tools = list["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|it| it["name"].as_str().unwrap()).collect();
    // In order, and without the one of another role.
    assert_eq!(
        names,
        ["add", "broken", "careful", "filter", "headers", "long", "missing", "panics", "scoped", "search", "slow"]
    );
    let search = &tools[9];
    assert_eq!((&search["title"], &search["description"]), (&json!("Search"), &json!("Finds notes.")));
    assert_eq!(search["annotations"], json!({ "readOnlyHint": true }));
    let input = &search["inputSchema"];
    assert_eq!((&input["type"], &input["additionalProperties"]), (&json!("object"), &json!(false)));
    assert_eq!(input["properties"]["words"]["maxLength"], 5);
    assert_eq!(input["required"], json!(["words"]));
    assert_eq!(tools[0]["inputSchema"], json!({ "type": "object", "additionalProperties": false }));
    assert_eq!(tools[0]["annotations"], json!({ "readOnlyHint": false, "destructiveHint": false }));
    assert_eq!(tools[10]["annotations"], json!({ "readOnlyHint": false, "destructiveHint": true }));
}

#[tokio::test]
async fn it_calls_a_tool_as_the_user() {
    let test = start(config()).await;
    let result = test.call("search", json!({ "words": "tea", "most": 3 })).await;
    assert_eq!(result["structuredContent"], json!({ "text": "ada tea 3" }));
    assert_eq!(result["content"], json!([{ "type": "text", "text": r#"{"text":"ada tea 3"}"# }]));
    assert_eq!(result["isError"], false);
    let result = test.call("careful", json!({ "words": "tea" })).await;
    assert_eq!((&result["structuredContent"], &result["content"][0]["text"]), (&json!("tea"), &json!("tea")));
    // Without arguments at all.
    assert_eq!(test.result("tools/call", json!({ "name": "add" })).await["structuredContent"], 1);
    // The same function, as a route.
    let route =
        test.client.post("/search").header("Authorization", &test.ada).json(&json!({ "words": "tea" })).send().await;
    assert_eq!(route.json::<Value>(), json!({ "text": "ada tea 0" }));
}

#[tokio::test]
async fn arguments_have_to_fit() {
    let test = start(config()).await;
    for (arguments, field) in [
        (json!({}), "words"),
        (json!({ "words": "" }), "/words"),
        (json!({ "words": "much too long" }), "/words"),
        (json!({ "words": 1 }), "/words"),
        (json!({ "words": "tea", "most": -1 }), "/most"),
        (json!({ "words": "tea", "wrods": "x" }), "wrods"),
    ] {
        let text = test.failure("search", arguments.clone()).await;
        assert!(text.starts_with("The arguments are not valid.") && text.contains(field), "{arguments}: {text}");
        assert!(!text.contains("much too long"), "{text}");
    }
    assert!(test.failure("add", json!({ "x": 1 })).await.contains("not valid"));
    assert_eq!(
        test.failure("careful", json!({ "words": "bad" })).await,
        "Some fields are not valid.\nwords: must be good"
    );
    let many: serde_json::Map<String, Value> =
        (0..500).map(|it| (format!("{it}{}", "y".repeat(50)), json!(1))).collect();
    assert!(test.failure("search", many.into()).await.len() < 3000);
    let many = test.failure("search", json!({ "words": "tea", "pages": vec!["x"; 900] })).await;
    assert_eq!(many.lines().count(), 9, "{many}");
    let many = test.failure("search", json!({ "words": "tea", "pages": vec!["x"; 5000] })).await;
    assert!(many.contains("too many values"), "{many}");
    let long = test.failure("search", json!({ "words": "x".repeat(20_000) })).await;
    assert!(long.contains("/words"), "{long}");
    let body = message("tools/call", json!({ "name": "add", "arguments": [1] }));
    assert_eq!(code(&test.send_with(&body, &[]).await), (200, -32602));
}

/// It would take three times as long for each level, and as much more memory.
#[tokio::test]
async fn arguments_that_go_deep() {
    let test = start(McpConfig { max_depth: 100, ..config() }).await;
    let deep = |levels, inside: Value| {
        (0..levels).fold(inside, |it, n| json!({ "op": (["and", "or", "not"][n % 3]), "args": [it] }))
    };
    let start = std::time::Instant::now();
    for (levels, inside, expected) in [
        (0, json!({ "op": "nor" }), "/filter"),
        (0, json!(7), "/filter"),
        (1, json!(7), "further inside"),
        (40, json!(7), "further inside"),
        (40, json!({ "op": "word", "word": 7 }), "further inside"),
    ] {
        let text = test.failure("filter", json!({ "filter": deep(levels, inside) })).await;
        assert!(text.contains(expected), "{levels}: {text}");
    }
    // What is beside it is still said.
    let text = test.failure("filter", json!({ "filter": deep(40, json!(7)), "most": "x" })).await;
    assert!(text.contains("/most"), "{text}");
    let good = json!({ "filter": deep(40, json!({ "op": "word", "word": "tea" })) });
    assert_eq!(test.call("filter", good).await["structuredContent"], 1);
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());

    // The arguments, `filter`, and two for each level.
    let test = Test { client: TestClient::new(app(test.issuer.auth(), config())), ..test };
    let word = json!({ "op": "word", "word": "tea" });
    let text = test.failure("filter", json!({ "filter": deep(8, word.clone()) })).await;
    assert!(text.contains("more than 16 levels deep"), "{text}");
    assert_eq!(test.call("filter", json!({ "filter": deep(7, word) })).await["structuredContent"], 1);
}

#[tokio::test]
async fn errors_say_no_more_than_they_should() {
    let test = start(config()).await;
    assert_eq!(test.failure("missing", json!({})).await, "There is no such note.");
    let body = message("tools/call", json!({ "name": "broken" }));
    let text = test.send_with(&body, &[("X-Request-Id", "r-1")]).await.text().to_string();
    assert!(text.contains("The tool failed. The ID of the request is r-1.") && !text.contains("secret"), "{text}");
    let text = test.failure("panics", json!({})).await;
    assert!(text.starts_with("The tool failed.") && !text.contains("secret"), "{text}");
    assert_eq!(test.failure("long", json!({})).await, "The result is too long to send. Ask for less.");
}

#[tokio::test]
async fn a_tool_does_not_get_the_token() {
    let test = start(config()).await;
    let body = message("tools/call", json!({ "name": "headers" }));
    let more = [("Cookie", "a=b"), ("Proxy-Authorization", "Basic eA=="), ("X-Other", "1")];
    let response: Value = test.send_with(&body, &more).await.json();
    let names = response["result"]["structuredContent"].as_array().unwrap();
    assert!(names.contains(&json!("x-other")));
    for name in ["authorization", "cookie", "proxy-authorization"] {
        assert!(!names.contains(&json!(name)), "{names:?}");
    }
}

#[tokio::test]
async fn who_may_call_what() {
    let test = start(config()).await;
    let list = message("tools/list", json!({}));
    let metadata = "resource_metadata=\"https://notes.example/.well-known/oauth-protected-resource/mcp\"";
    let nobody = test.send_with(&list, &[("Authorization", "")]).await;
    assert_eq!((nobody.status().as_u16(), nobody.header("www-authenticate")), (401, &*format!("Bearer {metadata}")));
    let other = format!("Bearer {}", test.issuer.token(json!({ "sub": "ada", "aud": "https://other.example" })));
    let other = test.send_with(&list, &[("Authorization", &other)]).await;
    let expected = format!("Bearer error=\"invalid_token\", {metadata}");
    assert_eq!((other.status().as_u16(), other.header("www-authenticate")), (401, &*expected));

    // Another role: as if there were no such tool.
    let secret = message("tools/call", json!({ "name": "secret" }));
    let unknown = message("tools/call", json!({ "name": "unknown" }));
    let (secret_text, unknown) = (test.send_with(&secret, &[]).await, test.send_with(&unknown, &[]).await);
    assert_eq!((code(&unknown), secret_text.text()), ((200, -32602), unknown.text()));
    let admin = test.issuer.bearer("eve", &["ADMIN"]);
    let without = test.send_with(&secret, &[("Authorization", &admin)]).await;
    assert!(without.status() == 403 && without.header("www-authenticate").contains("notes:wipe"));
    let claims = json!({ "sub": "eve", "roles": ["ADMIN"], "scope": "notes:wipe" });
    let admin = format!("Bearer {}", test.issuer.token(claims));
    let answer: Value = test.send_with(&secret, &[("Authorization", &admin)]).await.json();
    assert_eq!(answer["result"]["content"][0]["text"], "There is no such note.");
    let answer: Value = test.send_with(&list, &[("Authorization", &admin)]).await.json();
    assert!(answer["result"]["tools"].as_array().unwrap().iter().any(|it| it["name"] == "secret"));

    // A scope that is missing: the client learns which.
    let scoped = message("tools/call", json!({ "name": "scoped" }));
    let refused = test.send_with(&scoped, &[]).await;
    let expected = format!("Bearer error=\"insufficient_scope\", scope=\"notes:read\", {metadata}");
    assert_eq!((refused.status().as_u16(), refused.header("www-authenticate")), (403, &*expected));
    let token = format!("Bearer {}", test.issuer.token(json!({ "sub": "ada", "scope": "notes:read" })));
    assert_eq!(test.send_with(&scoped, &[("Authorization", &token)]).await.status(), 200);

    let document = test.client.get("/.well-known/oauth-protected-resource/mcp").send().await;
    assert_eq!(
        document.json::<Value>(),
        json!({
            "resource": URL,
            "authorization_servers": ["https://id.example"],
            "bearer_methods_supported": ["header"],
            "resource_name": "notes",
            "scopes_supported": ["notes:read"],
        })
    );
}

/// What a page of another site could use, if somebody is signed in to the application itself.
#[tokio::test]
async fn a_cookie_is_nobody() {
    let sessions = Sessions::new(MemoryStore::new(10), &SessionConfig::new("https://notes.example")).unwrap();
    let user = AuthUser::new("https://id.example", "ada", vec![]);
    let cookie = sessions.begin(&Method::POST, &HeaderMap::new(), user).await.unwrap();
    let cookie = cookie.to_str().unwrap().split(';').next().unwrap();
    let auth = Auth::new().with_sessions(sessions);
    let issuer = TestIssuer::start().await;
    // Also if a middleware has let the cookie pass.
    let mcp =
        Mcp::new("notes", "1", auth.clone(), config()).unwrap().tool(Tool::read("search", "Finds notes.", search));
    let inside = Router::new().merge(mcp.routes()).route_layer(auth.require_user());
    let inside = TestClient::new(inside.with_state(Desk { auth: auth.clone(), added: Arc::default() }));
    let mut test = Test { client: TestClient::new(app(auth, config())), ada: issuer.bearer("ada", &[]), issuer };
    let more = [("Authorization", ""), ("Cookie", cookie), ("Origin", "https://notes.example")];
    let list = message("tools/list", json!({}));
    assert_eq!(test.send_with(&list, &more).await.status(), 401);
    let outside = std::mem::replace(&mut test.client, inside);
    let refused = test.send_with(&list, &more).await;
    assert!(refused.status() == 401 && refused.header("www-authenticate").contains("resource_metadata"));
    test.client = outside;
    // For the application itself it is good.
    let own = test.client.post("/search").header("Cookie", cookie).header("Origin", "https://notes.example");
    assert_eq!(own.json(&json!({ "words": "tea" })).send().await.status(), 200);
}

#[tokio::test]
async fn changes_are_off_unless_somebody_wants_them() {
    let test = start(McpConfig::new(URL, "https://id.example")).await;
    let list = test.result("tools/list", json!({})).await;
    assert!(list["tools"].as_array().unwrap().iter().all(|it| it["annotations"]["readOnlyHint"] == true), "{list}");
    let add = message("tools/call", json!({ "name": "add" }));
    assert_eq!(code(&test.send_with(&add, &[]).await), (200, -32602));
}

#[tokio::test]
async fn it_is_from_here() {
    let mut config = config();
    config.origins = vec!["https://chat.example".to_string()];
    config.hosts = vec!["inside:8080".to_string()];
    let test = start(config).await;
    let list = message("tools/list", json!({}));
    for (header, value, status) in [
        ("Host", "notes.example:443", 200),
        ("Host", "NOTES.example", 200),
        ("Host", "inside:8080", 200),
        ("Host", "127.0.0.1:8080", 403),
        ("Host", "evil.example", 403),
        ("Origin", "https://notes.example", 200),
        ("Origin", "https://chat.example", 200),
        ("Origin", "http://notes.example", 403),
        ("Origin", "https://evil.example", 403),
        ("Origin", "null", 403),
    ] {
        assert_eq!(test.send_with(&list, &[(header, value)]).await.status(), status, "{header}: {value}");
    }
    assert_eq!(test.send_with(&list, &[("Content-Type", "text/plain")]).await.status(), 415);
    for method in ["GET", "DELETE"] {
        assert_eq!(test.client.request(method, "/mcp").send().await.status(), 405);
    }
}

#[tokio::test]
async fn headers_and_body_agree() {
    let test = start(config()).await;
    let call = message("tools/call", json!({ "name": "add" }));
    for (header, value) in [
        ("MCP-Protocol-Version", ""),
        ("MCP-Protocol-Version", "2025-11-25"),
        ("Mcp-Method", ""),
        ("Mcp-Method", "tools/list"),
        ("Mcp-Method", "Tools/call"),
        ("Mcp-Name", ""),
        ("Mcp-Name", "search"),
        ("Mcp-Name", "=?base64?c2VhcmNo?="),
        ("Mcp-Name", "=?base64?!?="),
    ] {
        assert_eq!(code(&test.send_with(&call, &[(header, value)]).await), (400, -32020), "{header}: {value}");
    }
    assert_eq!(
        test.send_with(&call, &[("Mcp-Name", "=?base64?YWRk?=")]).await.json::<Value>()["result"]["isError"],
        false
    );
    // Whoever is in front of this could have read the other one.
    let mut twice = test.client.post("/mcp").header("Host", "notes.example").header("Authorization", &test.ada);
    for (name, value) in [("MCP-Protocol-Version", "2026-07-28"), ("Mcp-Method", "tools/call"), ("Mcp-Name", "add")] {
        twice = twice.header(name, value);
    }
    assert_eq!(code(&twice.header("Mcp-Name", "search").json(&call).send().await), (400, -32020));

    let mut old = message("tools/list", json!({}));
    old["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("1900-01-01");
    let answer = test.send_with(&old, &[("MCP-Protocol-Version", "1900-01-01")]).await;
    assert_eq!(code(&answer), (400, -32022));
    let expected = json!({ "supported": ["2026-07-28", "2025-11-25", "2025-06-18"], "requested": "1900-01-01" });
    assert_eq!(answer.json::<Value>()["error"]["data"], expected);
    let mut bare = message("tools/list", json!({}));
    bare["params"]["_meta"].as_object_mut().unwrap().remove("io.modelcontextprotocol/clientCapabilities");
    assert_eq!(code(&test.send_with(&bare, &[]).await), (400, -32602));
    bare["params"] = json!({});
    assert_eq!(code(&test.send_with(&bare, &[]).await), (400, -32602));
}

#[tokio::test]
async fn messages_that_are_wrong() {
    let test = start(config()).await;
    for method in ["resources/list", "subscriptions/listen", "ping", "initialize"] {
        assert_eq!(code(&test.send_with(&message(method, json!({})), &[]).await), (404, -32601), "{method}");
    }
    let good = message("tools/list", json!({}));
    let with = |name: &str, value: Value| {
        let mut message = good.clone();
        message[name] = value;
        message
    };
    for (body, expected) in [
        (json!([good]), -32600),
        (json!("x"), -32600),
        (with("jsonrpc", json!("1.0")), -32600),
        (with("id", json!(null)), -32600),
        (with("id", json!(1.5)), -32600),
        (with("params", json!([1])), -32602),
        (json!({ "jsonrpc": "2.0", "id": 1, "result": {} }), -32600),
    ] {
        assert_eq!(code(&test.send_with(&body, &[]).await), (400, expected), "{body}");
    }
    let text = test.client.post("/mcp").header("Host", "notes.example").header("Authorization", &test.ada);
    let text = text.header("Content-Type", "application/json").body("[".repeat(10_000)).send().await;
    assert_eq!(code(&text), (400, -32700));
    let cursor = message("tools/list", json!({ "cursor": "x" }));
    assert_eq!(code(&test.send_with(&cursor, &[]).await), (200, -32602));
    // Nobody waits for an answer, and nothing is done.
    let mut call = message("tools/call", json!({ "name": "add" }));
    call.as_object_mut().unwrap().remove("id");
    let silent = test.send_with(&call, &[]).await;
    assert_eq!((silent.status().as_u16(), silent.text()), (202, ""));
    assert_eq!(test.call("add", json!({})).await["structuredContent"], 1);
    let long = message("tools/call", json!({ "name": "search", "arguments": { "words": "x".repeat(70_000) } }));
    assert_eq!(test.send_with(&long, &[]).await.status(), 413);
}

#[tokio::test]
async fn it_does_not_go_on_for_ever() {
    let test = start(McpConfig { time_limit: Duration::from_millis(100), ..config() }).await;
    let text = test.failure("slow", json!({})).await;
    assert_eq!(text, "The tool took too long, and was stopped. It may have changed something.");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(test.call("add", json!({})).await["structuredContent"], 1, "it was stopped");
}

#[tokio::test]
async fn how_much_one_user_can_ask_for() {
    let test = start(McpConfig { per_user: Rate::per_hour(2), ..config() }).await;
    let list = message("tools/list", json!({}));
    for status in [200, 200, 429] {
        assert_eq!(test.send_with(&list, &[]).await.status(), status);
    }
    let bob = test.issuer.bearer("bob", &[]);
    assert_eq!(test.send_with(&list, &[("Authorization", &bob)]).await.status(), 200);

    // Before anybody looks at the token.
    let test = start(McpConfig { per_address: Some(Rate::per_hour(2)), ..config() }).await;
    for status in [401, 401, 429] {
        let response = test.send_with(&list, &[("Authorization", "Bearer x")]).await;
        assert_eq!(response.status(), status);
        assert_eq!(!response.header("retry-after").is_empty(), status == 429);
    }

    for (config, both) in [
        (McpConfig { at_once_per_user: 1, ..config() }, StatusCode::TOO_MANY_REQUESTS),
        (McpConfig { at_once: 1, ..config() }, StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let test = start(config).await;
        let slow = message("tools/call", json!({ "name": "slow" }));
        let (first, second) = tokio::join!(test.send_with(&slow, &[]), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            test.send_with(&slow, &[]).await
        });
        assert_eq!((first.status(), second.status()), (StatusCode::OK, both));
        // Its place is free again.
        assert_eq!(test.send_with(&slow, &[]).await.status(), 200);
    }
}

/// The versions with `initialize`.
#[tokio::test]
async fn older_clients() {
    let test = start(config()).await;
    let none = [("MCP-Protocol-Version", ""), ("Mcp-Method", ""), ("Mcp-Name", "")];
    let ask = |method: &str, params: Value| json!({ "jsonrpc": "2.0", "id": "a", "method": method, "params": params });
    for (wanted, given) in [("2025-06-18", "2025-06-18"), ("2025-11-25", "2025-11-25"), ("2024-11-05", "2025-11-25")] {
        let response = test.send_with(&ask("initialize", json!({ "protocolVersion": wanted })), &none).await;
        assert!(response.headers().get("mcp-session-id").is_none());
        let result = response.json::<Value>()["result"].take();
        assert_eq!((&result["protocolVersion"], &result["serverInfo"]["name"]), (&json!(given), &json!("notes")));
        assert_eq!(result["instructions"], "Search first.");
    }
    let old = [("MCP-Protocol-Version", "2025-11-25"), ("Mcp-Method", ""), ("Mcp-Name", "")];
    // They have no such headers, but somebody in front of this could believe them.
    for (header, value) in [("Mcp-Method", "tools/list"), ("Mcp-Name", "search")] {
        let body = ask("tools/call", json!({ "name": "add" }));
        assert_eq!(code(&test.send_with(&body, &[old[0], (header, value)]).await), (400, -32020), "{header}");
    }
    let begin = ask("initialize", json!({}));
    assert_eq!(code(&test.send_with(&begin, &[none[0], ("Mcp-Method", "ping")]).await), (400, -32020));
    let ready = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    assert_eq!(test.send_with(&ready, &old).await.status(), 202);
    assert_eq!(test.send_with(&ask("ping", json!({})), &old).await.json::<Value>()["result"], json!({}));
    let list = test.send_with(&ask("tools/list", json!({})), &old).await.json::<Value>()["result"].take();
    assert!(list["tools"].is_array() && list.get("resultType").is_none() && list.get("ttlMs").is_none());
    let call = |name: &str| ask("tools/call", json!({ "name": name, "arguments": { "words": "tea" } }));
    let found = test.send_with(&call("search"), &old).await.json::<Value>()["result"].take();
    assert_eq!(found["structuredContent"], json!({ "text": "ada tea 0" }));
    // They know no other structure than an object.
    let found = test.send_with(&call("careful"), &old).await.json::<Value>()["result"].take();
    assert_eq!((found.get("structuredContent"), &found["content"][0]["text"]), (None, &json!("tea")));
    assert_eq!(code(&test.send_with(&ask("resources/list", json!({})), &old).await), (200, -32601));
    assert_eq!(test.send_with(&ask("tools/list", json!({})), &none).await.status(), 400);
}

type Client = RunningService<RoleClient, ()>;

async fn official(url: &str, token: &str, mode: ClientLifecycleMode) -> Option<Client> {
    let config = StreamableHttpClientTransportConfig::with_uri(url).auth_header(token);
    ().serve_with_lifecycle(StreamableHttpClientTransport::from_config(config), mode).await.ok()
}

/// `rmcp`, the official one for Rust, over a network and in both ways that it has.
#[tokio::test]
async fn the_official_client() {
    let issuer = TestIssuer::start().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let config = McpConfig { url: url.clone(), ..config() };
    let server = Server::new(app(issuer.auth(), config), Config { access_log: false, ..Config::default() });
    let server = tokio::spawn(server.serve(listener, std::future::pending()));
    let token = issuer.token(json!({ "sub": "ada" }));

    let modern = ClientLifecycleMode::Discover { preferred_versions: vec![ProtocolVersion::V_2026_07_28] };
    let auto =
        ClientLifecycleMode::Auto { preferred_versions: vec![ProtocolVersion::V_2026_07_28], legacy_version: None };
    for mode in [modern.clone(), auto, ClientLifecycleMode::Initialize] {
        let client = official(&url, &token, mode.clone()).await.unwrap();
        let tools = client.list_all_tools().await.unwrap();
        assert_eq!(tools.len(), 11, "{mode:?}");
        let arguments = json!({ "words": "tea" }).as_object().unwrap().clone();
        let result = client.call_tool(CallToolRequestParams::new("search").with_arguments(arguments)).await.unwrap();
        assert_eq!(result.structured_content, Some(json!({ "text": "ada tea 0" })), "{mode:?}");
        // What a model can put right is a result; the rest is an error.
        let wrong = client.call_tool(CallToolRequestParams::new("search")).await.unwrap();
        assert_eq!(wrong.is_error, Some(true));
        assert!(client.call_tool(CallToolRequestParams::new("unknown")).await.is_err());
        let scoped = client.call_tool(CallToolRequestParams::new("scoped")).await.unwrap_err();
        assert!(scoped.auth_challenge().is_some_and(|it| it.contains("notes:read")), "{scoped}");
        client.cancel().await.unwrap();
    }
    assert!(official(&url, "x", modern).await.is_none());
    server.abort();
}

#[test]
#[should_panic(expected = "cannot be the name")]
fn a_name_with_a_space() {
    let _ = Tool::<Desk>::read("add one", "Adds one.", add);
}

#[test]
#[should_panic(expected = "a struct with named fields")]
fn arguments_that_are_no_object() {
    async fn number(Json(it): Json<u32>) -> Result<Json<u32>, AppError> {
        Ok(Json(it))
    }
    let _ = Tool::<Desk>::read("number", "Gives it back.", number);
}

#[test]
#[should_panic(expected = "x-mcp-header")]
fn an_argument_in_a_header() {
    #[derive(Deserialize, JsonSchema)]
    struct Region {
        #[schemars(extend("x-mcp-header" = "Region"))]
        name: String,
    }
    async fn region(Json(it): Json<Region>) -> Result<Json<String>, AppError> {
        Ok(Json(it.name))
    }
    let _ = Tool::<Desk>::read("region", "Gives it back.", region);
}

#[test]
#[should_panic(expected = "two tools with the name add")]
fn two_with_one_name() {
    let mcp = Mcp::<Desk>::new("notes", "1", Auth::new(), McpConfig::new(URL, "https://id.example")).unwrap();
    // Also if both are left out.
    let _ = mcp.tool(Tool::change("add", "Adds one.", add)).tool(Tool::change("add", "Adds one.", add));
}
