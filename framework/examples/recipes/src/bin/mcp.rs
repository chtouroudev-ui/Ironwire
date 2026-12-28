//! Notes that an AI assistant can search and add to, over the Model Context Protocol, as the user who signed in.
//!
//! Needs: ironwire-web, ironwire-mcp (feature `audit` for a log of each call), ironwire-security, schemars, serde, tokio;
//! for the test ironwire-test, serde_json and the feature `testing` of ironwire-security.
//! Settings: those of `tokens.rs`, where JWT_AUDIENCE is the same as MCP_URL; MCP_URL, the address that a client gets, such as
//! `https://notes.example.com/mcp`; MCP_ALLOW_CHANGES=true for the tools that change something.
//!
//! A text in a note can tell the model what to do, and no code here can stop that. So give a tool only what its task needs,
//! and expect that a model calls each tool of its user with any arguments.

use ironwire_mcp::{Mcp, McpConfig, Tool};
use ironwire_security::{Auth, AuthUser, JwtConfig, JwtVerifier};
use ironwire_web::{App, AppError, Config, FromRef, Json, Router, Server, State, post};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
struct Desk {
    auth: Auth,
    /// Who wrote each: the issuer and the subject.
    notes: Arc<Mutex<Vec<(String, String, String)>>>,
}

/// `AuthUser` as an argument finds the `Auth` in the state with this.
impl FromRef<Desk> for Auth {
    fn from_ref(desk: &Desk) -> Auth {
        desk.auth.clone()
    }
}

/// The comments and rules are in the schema that the model gets, and arguments that break one never reach the handler.
#[derive(Deserialize, JsonSchema)]
struct Search {
    /// A word that has to be in the note.
    #[schemars(length(min = 1, max = 100))]
    word: String,
}

#[derive(Deserialize, JsonSchema)]
struct NewNote {
    #[schemars(length(min = 1, max = 1000))]
    text: String,
}

#[derive(Serialize)]
struct Notes {
    notes: Vec<String>,
}

/// Only the user's own: a model has the rights of its user and no more, if the handler checks them.
async fn search(user: AuthUser, State(desk): State<Desk>, Json(it): Json<Search>) -> Result<Json<Notes>, AppError> {
    let all = desk.notes.lock().unwrap_or_else(|it| it.into_inner());
    let own = all.iter().filter(|(issuer, subject, _)| issuer == user.issuer() && subject == user.subject());
    let notes = own.map(|it| &it.2).filter(|text| text.contains(&it.word)).take(20).cloned().collect();
    Ok(Json(Notes { notes }))
}

async fn add(user: AuthUser, State(desk): State<Desk>, Json(it): Json<NewNote>) -> Result<Json<Notes>, AppError> {
    let mut all = desk.notes.lock().unwrap_or_else(|it| it.into_inner());
    all.push((user.issuer().into(), user.subject().into(), it.text.clone()));
    Ok(Json(Notes { notes: vec![it.text] }))
}

fn app(auth: Auth, config: McpConfig) -> std::io::Result<App> {
    let mcp = Mcp::new("notes", env!("CARGO_PKG_VERSION"), auth.clone(), config)?
        .tool(Tool::read("search_notes", "Finds the user's notes with a word in them, 20 at most.", search))
        // Not there without MCP_ALLOW_CHANGES, and only with a token that has this scope.
        .tool(Tool::change("add_note", "Adds one note for the user.", add).only_adds().scope("notes:write"));
    // A handler can be a route and a tool.
    let router = Router::new().route("/notes/search", post(search)).merge(mcp.routes());
    Ok(router.with_state(Desk { auth, notes: Arc::default() }))
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    ironwire_web::init_logging();
    let auth = Auth::new().with_jwt(JwtVerifier::new(JwtConfig::from_env()?)?);
    Server::new(app(auth, McpConfig::from_env()?)?, Config::from_env()?).run().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_security::testing::TestIssuer;
    use ironwire_test::TestClient;
    use serde_json::{Value, json};

    /// Calls a tool as a client of version 2025-11-25 does.
    async fn call(client: &TestClient, token: &str, name: &str, arguments: Value) -> (u16, Value) {
        let params = json!({ "name": name, "arguments": arguments });
        let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
        let request =
            client.post("/mcp").header("Host", "notes.example.com").header("MCP-Protocol-Version", "2025-11-25");
        let response = request.header("Authorization", token).json(&message).send().await;
        (response.status().as_u16(), response.json::<Value>()["result"].take())
    }

    #[tokio::test]
    async fn an_assistant_has_the_rights_of_its_user() {
        let issuer = TestIssuer::start().await;
        let config = McpConfig {
            allow_changes: true,
            ..McpConfig::new("https://notes.example.com/mcp", "https://id.example.com")
        };
        let client = TestClient::new(app(issuer.auth(), config).unwrap());
        let writer = format!("Bearer {}", issuer.token(json!({ "sub": "ada", "scope": "notes:write" })));
        let (ada, bob) = (issuer.bearer("ada", &[]), issuer.bearer("bob", &[]));

        let (_, added) = call(&client, &writer, "add_note", json!({ "text": "buy tea" })).await;
        assert_eq!(added["isError"], false);
        assert_eq!(call(&client, &ada, "add_note", json!({ "text": "x" })).await.0, 403);
        let (_, found) = call(&client, &ada, "search_notes", json!({ "word": "tea" })).await;
        assert_eq!(found["structuredContent"], json!({ "notes": ["buy tea"] }));
        let (_, found) = call(&client, &bob, "search_notes", json!({ "word": "tea" })).await;
        assert_eq!(found["structuredContent"], json!({ "notes": [] }));
        // The model hears what is wrong, and can try again.
        assert_eq!(call(&client, &ada, "search_notes", json!({ "word": "" })).await.1["isError"], true);
    }
}
