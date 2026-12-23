//! What a client gets, over HTTP.

use ironwire_graphql::async_graphql::{self, Context, Error, Object, SimpleObject};
use ironwire_graphql::{Answer, Graph, GraphBuilder, GraphRequest};
use ironwire_test::{TestClient, TestResponse};
use ironwire_web::{AppError, Router, State, StatusCode, post};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

struct User(&'static str);

#[derive(SimpleObject)]
#[graphql(complex)]
struct Node {
    name: String,
}

#[async_graphql::ComplexObject]
impl Node {
    async fn child(&self) -> Node {
        Node { name: format!("{}.", self.name) }
    }
}

struct Query;

#[Object]
impl Query {
    async fn hello(&self, context: &Context<'_>, name: Option<String>) -> String {
        let user = context.data_unchecked::<User>();
        format!("hello {} from {}", name.unwrap_or_default(), user.0)
    }

    async fn node(&self) -> Node {
        Node { name: "n".to_string() }
    }

    #[graphql(complexity = "first as usize * child_complexity")]
    async fn nodes(&self, #[graphql(validator(maximum = 1000))] first: u32) -> Vec<Node> {
        (0..first).map(|it| Node { name: it.to_string() }).collect()
    }

    #[graphql(complexity = 0)]
    async fn free(&self) -> bool {
        true
    }

    async fn missing(&self) -> Result<Option<String>, AppError> {
        Err(AppError::not_found().with_cause("secret of the cause"))
    }

    async fn taken(&self) -> Result<Option<String>, AppError> {
        Err(AppError::conflict("The name is taken."))
    }

    async fn broken(&self) -> Result<Option<String>, AppError> {
        Err(AppError::internal("secret of the database"))
    }

    /// As with `?` on the error of some library.
    async fn careless(&self) -> async_graphql::Result<Option<String>> {
        Err(std::io::Error::other("secret of the disk"))?
    }

    async fn written(&self) -> async_graphql::Result<Option<String>> {
        Err(Error::new("Written for the client."))
    }

    async fn slow(&self) -> bool {
        tokio::time::sleep(Duration::from_secs(60)).await;
        true
    }
}

struct Mutation(Arc<AtomicU32>);

#[Object]
impl Mutation {
    async fn add(&self) -> u32 {
        self.0.fetch_add(1, Ordering::SeqCst) + 1
    }
}

type Schema = Graph<Query, Mutation>;

async fn graphql(State(graph): State<Schema>, request: GraphRequest) -> Answer {
    graph.run(request.data(User("ada"))).await
}

fn client(change: impl FnOnce(GraphBuilder<Query, Mutation>) -> GraphBuilder<Query, Mutation>) -> TestClient {
    let graph = change(Graph::new(Query, Mutation(Arc::default()))).finish();
    TestClient::new(Router::new().route("/graphql", post(graphql)).with_state(graph))
}

async fn send(client: &TestClient, body: Value) -> TestResponse {
    client.post("/graphql").json(&body).send().await
}

/// The data and the texts of the errors.
async fn ask(client: &TestClient, query: &str) -> (Value, Vec<String>) {
    let response = send(client, json!({ "query": query })).await;
    assert_eq!(response.status(), 200);
    let mut all: Value = response.json();
    let errors = all["errors"].as_array().cloned().unwrap_or_default();
    (all["data"].take(), errors.iter().map(|it| it["message"].as_str().unwrap().to_string()).collect())
}

#[tokio::test]
async fn questions_and_answers() {
    let client = client(|it| it);
    let body = json!({
        "query": "query a { free } query b($name: String!) { hello(name: $name) }",
        "operationName": "b",
        "variables": { "name": "you" },
    });
    let response = send(&client, body).await;
    assert_eq!((response.status(), response.header("content-type")), (StatusCode::OK, "application/json"));
    assert_eq!(response.json::<Value>(), json!({ "data": { "hello": "hello you from ada" } }));
    assert_eq!(ask(&client, "mutation { a: add b: add }").await.0, json!({ "a": 1, "b": 2 }));
    assert_eq!(ask(&client, "{ node { child { name } } }").await.0, json!({ "node": { "child": { "name": "n." } } }));

    let (data, errors) = ask(&client, "{ nonsense }").await;
    assert!(data.is_null() && errors.len() == 1, "{errors:?}");
    assert_eq!(ask(&client, "{ free").await.1.len(), 1);
    assert_eq!(ask(&client, "{ nodes(first: 2000) { name } }").await.0, Value::Null);

    // Clients that know the kind of answer get a status too.
    let kind = "application/graphql-response+json";
    for (query, status) in [("{ free }", 200), ("{ missing }", 200), ("{ nonsense }", 400), ("{", 400)] {
        let request = client.post("/graphql").header("accept", kind).json(&json!({ "query": query }));
        let response = request.send().await;
        assert_eq!((response.status().as_u16(), response.header("content-type")), (status, kind), "{query}");
    }
}

/// A page of another site can send these with the cookies of a user, and JSON not.
#[tokio::test]
async fn only_json_by_post() {
    let client = client(|it| it);
    let body = "{\"query\":\"mutation { add }\"}";
    for kind in ["text/plain", "application/x-www-form-urlencoded", "multipart/form-data; boundary=x", ""] {
        let response = client.post("/graphql").header("content-type", kind).body(body).send().await;
        assert_eq!(response.status(), 415, "{kind}");
    }
    assert_eq!(client.get("/graphql?query=%7Bfree%7D").send().await.status(), 405);
    // Many in one would pass by the limits.
    let many = json!([{ "query": "{ free }" }, { "query": "{ free }" }]);
    assert_eq!(send(&client, many).await.status(), 422);
    assert_eq!(ask(&client, "mutation { add }").await.0, json!({ "add": 1 }));
}

#[tokio::test]
async fn errors_keep_secrets() {
    let client = client(|it| it);
    for (field, text, status) in [
        ("missing", "Not Found", Some(404)),
        ("taken", "The name is taken.", Some(409)),
        ("broken", "Internal Server Error", Some(500)),
        ("careless", "Internal Server Error", Some(500)),
        ("written", "Written for the client.", None),
    ] {
        let query = format!("{{ free {field} }}");
        let response = send(&client, json!({ "query": query })).await;
        assert!(!response.text().contains("secret"), "{}", response.text());
        let all: Value = response.json();
        // The other fields are there. This one is not even `null`.
        assert_eq!(all["data"], json!({ "free": true }));
        let error = &all["errors"][0];
        assert_eq!((error["message"].as_str(), error["extensions"]["status"].as_u64()), (Some(text), status));
        assert_eq!(error["path"], json!([field]));
    }
}

#[tokio::test]
async fn limits() {
    let client = client(|it| it.max_depth(4).max_cost(20).max_length(2000).time_limit(Duration::from_millis(200)));
    let nodes = |count: u32| format!("{{ nodes(first: {count}) {{ name }} }}");
    let names = |count: usize| (0..count).map(|it| format!("a{it}: free ")).collect::<String>();
    let deep = |count: usize| format!("{{ node {}{{ name }}{} }}", "{ child ".repeat(count), " }".repeat(count));
    for fine in [nodes(20), format!("{{ {} }}", names(150)), deep(2)] {
        assert_eq!(ask(&client, &fine).await.1, Vec::<String>::new(), "{fine}");
    }
    for (bad, text) in [
        (nodes(21), "too complex"),
        (deep(3), "too deep"),
        // They cost nothing, but there are many of them.
        (format!("{{ {} }}", (0..201).map(|it| format!("f{it}:free ")).collect::<String>()), "too complex"),
        (format!("{{ {} }}", "free ".repeat(500)), "too long"),
        (format!("{{ {} }}", "a(".repeat(100)), "too deep"),
        ("{ ...f } fragment f on Query { ...f }".to_string(), "in itself"),
        ("{ slow }".to_string(), "too long"),
        (format!("{{ free {} }}", "@include(if: true) ".repeat(9)), "directives"),
    ] {
        let start = Instant::now();
        let (data, errors) = ask(&client, &bad).await;
        assert!(data.is_null() && errors[0].contains(text), "{bad}: {errors:?}");
        assert!(start.elapsed() < Duration::from_secs(5), "{bad}: {:?}", start.elapsed());
    }
}

/// Each fragment has the next one twice: 2 to the 30 fields in some 1,500 bytes. The limits
/// of `async-graphql` would count them one by one.
#[tokio::test]
async fn a_short_query_that_is_long() {
    let client = client(|it| it);
    let mut query = "{ ...f0 }".to_string();
    for number in 0..30 {
        query += &format!(" fragment f{number} on Query {{ ...f{0} ...f{0} }}", number + 1);
    }
    query += " fragment f30 on Query { free }";
    let start = Instant::now();
    let (data, errors) = ask(&client, &query).await;
    assert!(data.is_null() && errors[0].contains("too complex"), "{errors:?}");
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
}

/// `async-graphql` goes through a fragment for each operation that uses it, and through those
/// that nobody uses.
#[tokio::test]
async fn many_operations_and_fragments() {
    let client = client(|it| it);
    let operations = |count: usize| (0..count).map(|it| format!("query q{it}{{...f}}")).collect::<String>();
    let fields = |count: usize| format!("fragment f on Query{{{}}}", "free ".repeat(count));
    let unused = |count: usize| (0..count).map(|it| format!("fragment g{it} on Query{{free}}")).collect::<String>();
    for (bad, text) in [
        (operations(900) + &fields(1000), "too many operations or fragments"),
        ("{free}".to_string() + &unused(500), "too many operations or fragments"),
        (operations(20) + &fields(1000), "too complex"),
        ("{free}".to_string() + &unused(3) + &fields(3000), "too complex"),
    ] {
        let start = Instant::now();
        let (data, errors) = ask(&client, &bad).await;
        assert!(data.is_null() && errors[0].contains(text), "{errors:?}");
        assert!(start.elapsed() < Duration::from_millis(500), "{:?}", start.elapsed());
    }
    let body = json!({ "query": operations(20) + &fields(50), "operationName": "q3" });
    let answer: Value = send(&client, body).await.json();
    assert_eq!(answer["data"]["free"], true, "{answer}");
}

/// The parser calls itself for each bracket, and has only so much room.
#[tokio::test]
async fn many_brackets() {
    let client = client(|it| it.max_length(1_000_000));
    for one in ["{a", "{a(b:[", "{a(b:{c:", "{...on Query"] {
        let (data, errors) = ask(&client, &one.repeat(10_000)).await;
        assert!(data.is_null() && errors[0].contains("too deep"), "{one}: {errors:?}");
    }
}

#[tokio::test]
async fn who_may_see_the_schema() {
    let ask_for = "{ __schema { queryType { name } } }";
    let hidden = client(|it| it);
    let (mut data, errors) = ask(&hidden, ask_for).await;
    assert_eq!((data["__schema"].take(), errors), (Value::Null, vec![]));
    assert!(!ask(&hidden, "{ fre }").await.1[0].contains("free"));
    let public = client(|it| it.public_schema());
    assert_eq!(ask(&public, ask_for).await.0["__schema"]["queryType"]["name"], "Query");
    assert!(ask(&public, "{ fre }").await.1[0].contains("free"));
    let sdl = Graph::new(Query, Mutation(Arc::default())).finish().sdl();
    assert!(sdl.contains("type Query {") && sdl.contains("hello(name: String): String!"), "{sdl}");
}
