//! The route: who may ask, what they ask for, and what they get.

use crate::config::Place;
use crate::protocol::{self, Call, INVALID_PARAMS, Message, Refused, UNKNOWN_METHOD, VERSIONS};
use crate::{McpConfig, Tool};
use bytes::Bytes;
use futures_util::FutureExt;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use ironwire_limits::RateLimit;
use ironwire_security::{Auth, AuthUser};
use ironwire_web::{
    AppError, Body, FromRequest, IntoResponse, Json, PeerAddr, Request, RequestId, Response, Router, State, get,
    measure, post,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// For how long a client can keep what it was told, in milliseconds. Only for itself: another user can have other tools.
const KEEP: u32 = 60_000;

/// The tools of an application, at one address. **There are none** but those that `tool` adds.
///
/// Each request needs an access token, which `Auth` checks as for every other route. Cookies do not count here, so a
/// page of another site can do nothing in the name of who looks at it. There are no sessions: each request is for itself, and
/// any instance can answer it.
pub struct Mcp<S> {
    inner: Inner<S>,
    names: Vec<String>,
}

struct Inner<S> {
    name: String,
    version: String,
    instructions: Option<String>,
    auth: Auth,
    config: McpConfig,
    place: Place,
    /// In the order of their names, as the protocol asks, so that a client sees at once that nothing is new.
    tools: Vec<Tool<S>>,
    users: RateLimit,
    addresses: Option<RateLimit>,
    places: Arc<Semaphore>,
    /// How many tools run for each user who has any.
    running: Arc<Mutex<HashMap<String, usize>>>,
    #[cfg(feature = "audit")]
    log: Option<(ironwire_audit::Audit, ironwire_data::Database)>,
}

impl<S> fmt::Debug for Mcp<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mcp").field("url", &self.inner.config.url).field("tools", &self.names).finish_non_exhaustive()
    }
}

impl<S: Clone + Send + Sync + 'static> Mcp<S> {
    /// No tools yet, for an application with this name and version. `auth` has to let in access tokens for
    /// `McpConfig::url`, and no others.
    pub fn new(name: &str, version: &str, auth: Auth, config: McpConfig) -> io::Result<Mcp<S>> {
        let inner = Inner {
            name: name.into(),
            version: version.into(),
            instructions: None,
            auth,
            place: config.place()?,
            tools: Vec::new(),
            users: RateLimit::new("mcp-user", config.per_user),
            addresses: config.per_address.map(|it| RateLimit::new("mcp-address", it)),
            places: Arc::new(Semaphore::new(config.at_once)),
            running: Arc::default(),
            config,
            #[cfg(feature = "audit")]
            log: None,
        };
        Ok(Mcp { inner, names: Vec::new() })
    }

    /// Says to a model how to use the tools together.
    pub fn instructions(mut self, text: &str) -> Mcp<S> {
        self.inner.instructions = Some(text.into());
        self
    }

    /// One more tool. One that changes something is left out unless `McpConfig::allow_changes` says otherwise.
    ///
    /// # Panics
    ///
    /// If there is one with this name.
    pub fn tool(mut self, tool: Tool<S>) -> Mcp<S> {
        assert!(!self.names.contains(&tool.name), "there are two tools with the name {}", tool.name);
        self.names.push(tool.name.clone());
        if tool.changes && !self.inner.config.allow_changes {
            tracing::info!(tool = tool.name, "a tool that changes something is left out");
            return self;
        }
        self.inner.tools.push(tool);
        self.inner.tools.sort_by(|one, other| one.name.cmp(&other.name));
        self
    }

    /// Writes each call into the audit log: `tool.called` before the tool runs, and `tool.answered` with how it ended. Both
    /// have the user, the tool and the ID of the request; neither has the arguments or the result. If the first cannot be
    /// written, the tool does not run. If there is no second, the application was stopped, or the client
    /// went away in a way that stops the tool, and nobody knows how far it came. A call that the user has no right to is `tool.refused`.
    ///
    /// What a tool changes is for the tool to write, in the transaction of the change.
    #[cfg(feature = "audit")]
    pub fn audit(mut self, audit: ironwire_audit::Audit, db: ironwire_data::Database) -> Mcp<S> {
        self.inner.log = Some((audit, db));
        self
    }

    /// The route of the tools, and the document that tells a client where to get a token for them (RFC 9728). Everybody can
    /// read that one.
    pub fn routes(self) -> Router<S> {
        // Not those of a tool that only some can see. They learn it when they call it.
        let open = self.inner.tools.iter().filter(|it| it.role.is_none());
        let mut scopes: Vec<&String> = open.filter_map(|it| it.scope.as_ref()).collect();
        scopes.sort();
        scopes.dedup();
        let mut document = json!({
            "resource": self.inner.config.url,
            "authorization_servers": self.inner.config.authorization_servers,
            "bearer_methods_supported": ["header"],
            "resource_name": self.inner.name,
        });
        if !scopes.is_empty() {
            document["scopes_supported"] = json!(scopes);
        }
        let (path, metadata) = (self.inner.place.path.clone(), self.inner.place.metadata.clone());
        let inner = Arc::new(self.inner);
        let tools = move |State(state): State<S>, id: RequestId, request: Request| {
            let inner = inner.clone();
            async move { inner.answer(state, id, request).await }
        };
        let document = move || {
            let document = document.clone();
            async move { Json(document) }
        };
        Router::new().route(&path, post(tools)).route(&metadata, get(document))
    }
}

/// How a call of a tool has ended, for the log and for the metric.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Done,
    /// The tool said no: 4xx.
    Declined,
    Failed,
    Late,
    TooLong,
}

impl Outcome {
    fn name(self) -> &'static str {
        match self {
            Outcome::Done => "done",
            Outcome::Declined => "declined",
            Outcome::Failed => "failed",
            Outcome::Late => "late",
            Outcome::TooLong => "too_long",
        }
    }
}

/// A place among those that run, until it is dropped.
struct Running {
    all: Arc<Mutex<HashMap<String, usize>>>,
    user: String,
    _place: OwnedSemaphorePermit,
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut all = self.all.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = all.get_mut(&self.user) {
            *count -= 1;
            if *count == 0 {
                all.remove(&self.user);
            }
        }
    }
}

/// What the answer is instead of a result.
enum No {
    /// As from every other route.
    Http(AppError),
    Rpc(Refused),
}

impl From<AppError> for No {
    fn from(error: AppError) -> No {
        No::Http(error)
    }
}

impl From<Refused> for No {
    fn from(refused: Refused) -> No {
        No::Rpc(refused)
    }
}

impl<S: Clone + Send + Sync + 'static> Inner<S> {
    async fn answer(&self, state: S, id: RequestId, request: Request) -> Response {
        match self.handle(state, id, request).await {
            Ok(response) => response,
            Err(No::Rpc(refused)) => refused.into_response(),
            Err(No::Http(error)) => self.challenge(error.into_response()),
        }
    }

    /// Tells a client without the right token where to get one.
    fn challenge(&self, mut response: Response) -> Response {
        if let Some(old) = response.headers().get(header::WWW_AUTHENTICATE).and_then(|it| it.to_str().ok()) {
            let between = if old.contains(' ') { "," } else { "" };
            let new = format!("{old}{between} resource_metadata=\"{}\"", self.place.metadata_url);
            // The path has only plain characters.
            let new = HeaderValue::try_from(new).expect("it is ASCII");
            response.headers_mut().insert(header::WWW_AUTHENTICATE, new);
        }
        response
    }

    /// Whether it comes from a place that may ask at all.
    fn is_from_here(&self, headers: &HeaderMap) -> bool {
        let text =
            |name| headers.get_all(name).iter().map(|it: &HeaderValue| it.to_str().unwrap_or("")).collect::<Vec<_>>();
        let hosts = text(header::HOST);
        let is_host = |it: &&str| self.place.hosts.iter().any(|host| host.eq_ignore_ascii_case(it));
        let is_origin = |it: &&str| self.place.origins.iter().any(|origin| origin == it);
        hosts.len() == 1 && hosts.iter().all(is_host) && text(header::ORIGIN).iter().all(is_origin)
    }

    async fn handle(&self, state: S, id: RequestId, mut request: Request) -> Result<Response, No> {
        // First what costs nothing.
        if !self.is_from_here(request.headers()) {
            tracing::debug!("a request for the tools has another Host or Origin");
            return Err(AppError::new(StatusCode::FORBIDDEN)
                .with_detail("This is not for that Host or Origin.")
                .into());
        }
        if let Some(addresses) = &self.addresses {
            let address = PeerAddr::of(request.extensions()).map(|it| it.network().to_string());
            addresses.check(address.as_deref().unwrap_or("none")).await?;
        }
        // A session of a browser is not the word of its user that an assistant may do this, also if a middleware has
        // let it pass.
        request.headers_mut().remove(header::COOKIE);
        let user = self.auth.identify_again(&mut request).await?;
        // The length, so that no two users look the same.
        let name = format!("{}:{}{}", user.issuer().len(), user.issuer(), user.subject());
        self.users.check(&name).await?;

        let kind = request.headers().get(header::CONTENT_TYPE).and_then(|it| it.to_str().ok()).unwrap_or("");
        if !kind.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json") {
            let error = AppError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE);
            return Err(error.with_detail("The Content-Type has to be application/json.").into());
        }
        let body = Bytes::from_request(&mut request, &()).await?;
        if body.len() > self.config.max_request {
            return Err(AppError::new(StatusCode::PAYLOAD_TOO_LARGE).into());
        }
        let call = match protocol::read(request.headers(), &body)? {
            Message::Call(call) => call,
            Message::Notification => return Ok(StatusCode::ACCEPTED.into_response()),
        };
        drop(body);
        let result = match (call.method.as_str(), call.is_modern) {
            ("initialize", false) => json!({
                "protocolVersion": protocol::agree(&call.params),
                "capabilities": { "tools": {} },
                "serverInfo": self.info(),
            }),
            ("ping", false) => json!({}),
            ("server/discover", true) => json!({
                "supportedVersions": VERSIONS,
                "capabilities": { "tools": {} },
                "ttlMs": KEEP,
                "cacheScope": "private",
            }),
            ("tools/list", is_modern) => self.list(&user, &call, is_modern)?,
            ("tools/call", _) => self.call(state, id, &user, &name, &call, request).await?,
            (_, is_modern) => {
                // Older clients take a 404 for the end of a session.
                let status = if is_modern { StatusCode::NOT_FOUND } else { StatusCode::OK };
                return Err(Refused::new(status, UNKNOWN_METHOD, "Method not found").to(&call.id).into());
            }
        };
        Ok(self.wrap(&call, result))
    }

    fn info(&self) -> Value {
        json!({ "name": self.name, "version": self.version })
    }

    /// The result as an answer to this call.
    fn wrap(&self, call: &Call, mut result: Value) -> Response {
        if let Some(text) = &self.instructions
            && ["initialize", "server/discover"].contains(&call.method.as_str())
        {
            result["instructions"] = json!(text);
        }
        if call.is_modern {
            result["resultType"] = json!("complete");
            result["_meta"] = json!({ "io.modelcontextprotocol/serverInfo": self.info() });
        }
        protocol::answer(StatusCode::OK, &json!({ "jsonrpc": "2.0", "id": call.id, "result": result }))
    }

    /// Whether there is such a tool for this user.
    fn is_for(tool: &Tool<S>, user: &AuthUser) -> bool {
        tool.role.as_ref().is_none_or(|it| user.has_role(it))
    }

    /// One whose scope is missing is there too: a client has to know of it to ask its user for the scope.
    fn list(&self, user: &AuthUser, call: &Call, is_modern: bool) -> Result<Value, Refused> {
        if call.params.get("cursor").is_some_and(|it| !it.is_null()) {
            return Err(Refused::new(StatusCode::OK, INVALID_PARAMS, "There is only one page").to(&call.id));
        }
        let tools: Vec<Value> = self.tools.iter().filter(|it| Self::is_for(it, user)).map(Tool::describe).collect();
        let mut result = json!({ "tools": tools });
        if is_modern {
            result["ttlMs"] = json!(KEEP);
            result["cacheScope"] = json!("private");
        }
        Ok(result)
    }

    /// A place for one more, or 429 if this user has enough, or 503 if all have.
    fn enter(&self, user: &str) -> Result<Running, AppError> {
        let soon = |error: AppError| error.with_header(header::RETRY_AFTER, HeaderValue::from_static("1"));
        let place = self.places.clone().try_acquire_owned();
        let place = place.map_err(|_| soon(AppError::new(StatusCode::SERVICE_UNAVAILABLE)))?;
        let mut all = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        let count = all.entry(user.into()).or_default();
        if *count >= self.config.at_once_per_user {
            // With no place for one at all, nobody would take it away again.
            if *count == 0 {
                all.remove(user);
            }
            let error = AppError::new(StatusCode::TOO_MANY_REQUESTS).with_detail("Too many tools run for you at once.");
            return Err(soon(error));
        }
        *count += 1;
        Ok(Running { all: self.running.clone(), user: user.into(), _place: place })
    }

    async fn call(
        &self,
        state: S,
        id: RequestId,
        user: &AuthUser,
        name: &str,
        call: &Call,
        request: Request,
    ) -> Result<Value, No> {
        let refused = |why: &str| Refused::new(StatusCode::OK, INVALID_PARAMS, why).to(&call.id);
        let tool = call.params.get("name").and_then(Value::as_str);
        let tool = tool.and_then(|name| self.tools.iter().find(|it| it.name == name));
        let Some(tool) = tool else { return Err(refused("Unknown tool").into()) };
        // One without the role hears the same as if there were none, but the log knows.
        if !Self::is_for(tool, user) {
            if let Err(error) = self.note(user, tool, &id, "tool.refused", None).await {
                // Another answer would say that there is one.
                tracing::error!(tool = tool.name, cause = causes(&error), "the audit log has no refused call");
            }
            return Err(refused("Unknown tool").into());
        }
        if let Some(scope) = &tool.scope
            && let Err(error) = user.require_scope(scope)
        {
            self.note(user, tool, &id, "tool.refused", None).await?;
            return Err(error.into());
        }
        let arguments = match call.params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(it @ Value::Object(_)) => it.clone(),
            Some(_) => return Err(refused("The arguments have to be an object").into()),
        };
        let _running = self.enter(name)?;
        // The model can read this, and try again.
        if let Err(why) = tool.arguments.check(&arguments, self.config.max_depth) {
            measure::count(
                &measure::TOOL_CALLS,
                &[("tool", tool.name.clone().into()), ("outcome", "not_valid".into())],
            );
            return Ok(failure(why));
        }
        self.note(user, tool, &id, "tool.called", None).await?;
        let start = Instant::now();
        let request = inside(request, &arguments);
        // The first is inside too: it can panic before it is a future.
        let run = AssertUnwindSafe(async { (tool.run)(request, state).await }).catch_unwind();
        let result = tokio::time::timeout(self.config.time_limit, run).await;
        let result = result.map(|it| it.unwrap_or_else(|_| Err(AppError::internal("the tool panicked"))));
        let (outcome, result) = self.outcome(tool, &id, call.is_modern, result.ok());
        let seconds = start.elapsed().as_secs_f64();
        tracing::info!(tool = tool.name, outcome = outcome.name(), seconds, "a tool was called");
        measure::count(&measure::TOOL_CALLS, &[("tool", tool.name.clone().into()), ("outcome", outcome.name().into())]);
        if let Err(error) = self.note(user, tool, &id, "tool.answered", Some(outcome)).await {
            // It has run, and saying something else would make a model call it again.
            tracing::error!(tool = tool.name, cause = causes(&error), "the audit log has no end of a call");
        }
        Ok(result)
    }

    /// What a model gets to know of how it ended. `None` if it took too long.
    fn outcome(
        &self,
        tool: &Tool<S>,
        id: &RequestId,
        is_modern: bool,
        result: Option<Result<Value, AppError>>,
    ) -> (Outcome, Value) {
        let perhaps = if tool.changes { " It may have changed something." } else { "" };
        let value = match result {
            None => return (Outcome::Late, failure(format!("The tool took too long, and was stopped.{perhaps}"))),
            Some(Ok(value)) => value,
            Some(Err(error)) if error.status().is_server_error() => {
                tracing::error!(
                    tool = tool.name,
                    status = error.status().as_u16(),
                    cause = causes(&error),
                    "a tool failed"
                );
                return (Outcome::Failed, failure(format!("The tool failed. The ID of the request is {}.", id.0)));
            }
            Some(Err(error)) => {
                if error.cause().is_some() {
                    tracing::info!(tool = tool.name, cause = causes(&error), "a tool declined");
                }
                let status = error.status();
                let mut text = error.detail().or(status.canonical_reason()).unwrap_or("Error").to_string();
                for it in error.fields() {
                    text.push_str(&format!("\n{}: {}", it.field, it.message));
                }
                return (Outcome::Declined, failure(text));
            }
        };
        // A text is a text, and not JSON of one.
        let text = value.as_str().map_or_else(|| value.to_string(), str::to_string);
        if text.len() > self.config.max_result {
            tracing::warn!(tool = tool.name, bytes = text.len(), "the result of a tool is too long");
            let why = if tool.changes { "It has done its work, but the" } else { "The" };
            return (Outcome::TooLong, failure(format!("{why} result is too long to send. Ask for less.")));
        }
        let mut result = json!({ "content": [{ "type": "text", "text": text }], "isError": false });
        // The older versions know only objects.
        if value.is_object() || is_modern {
            result["structuredContent"] = value;
        }
        (Outcome::Done, result)
    }

    /// Writes into the audit log, if there is one.
    #[cfg(feature = "audit")]
    async fn note(
        &self,
        user: &AuthUser,
        tool: &Tool<S>,
        id: &RequestId,
        action: &str,
        outcome: Option<Outcome>,
    ) -> Result<(), AppError> {
        let Some((audit, db)) = &self.log else { return Ok(()) };
        let mut entry = ironwire_audit::Entry::by(user, action).via("mcp").on("tool", &tool.name).request(id);
        if let Some(outcome) = outcome {
            entry = entry.with("outcome", outcome.name())?;
        }
        let transaction = db.begin().await?;
        audit.record(&transaction, entry).await?;
        transaction.commit().await?;
        Ok(())
    }

    #[cfg(not(feature = "audit"))]
    async fn note(
        &self,
        _: &AuthUser,
        _: &Tool<S>,
        _: &RequestId,
        _: &str,
        _: Option<Outcome>,
    ) -> Result<(), AppError> {
        Ok(())
    }
}

/// What a tool gets: the arguments as a body, and all that the server knows of the request, but not the token.
fn inside(request: Request, arguments: &Value) -> Request {
    let (mut parts, _) = request.into_parts();
    for name in [header::AUTHORIZATION, header::PROXY_AUTHORIZATION, header::COOKIE, header::CONTENT_LENGTH] {
        parts.headers.remove(name);
    }
    parts.headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    Request::from_parts(parts, Body::from(arguments.to_string()))
}

/// An error that the model reads.
fn failure(text: impl Into<String>) -> Value {
    json!({ "content": [{ "type": "text", "text": text.into() }], "isError": true })
}

/// The cause of an error and what caused it, for the log.
fn causes(error: &AppError) -> String {
    let mut text = error.to_string();
    let mut next = error.cause().map(|it| &**it as &dyn std::error::Error);
    while let Some(error) = next {
        text.push_str(&format!(": {error}"));
        next = error.source();
    }
    text
}
