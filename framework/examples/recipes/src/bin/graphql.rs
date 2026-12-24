//! GraphQL, with limits on what a query can cost.
//!
//! Needs: ironwire-web, ironwire-graphql, async-graphql without its default features (its macros
//! ask for a crate of that name), tokio; for the tests ironwire-test, serde_json.

use async_graphql::{Context, EmptyMutation, Object, SimpleObject};
use ironwire_graphql::{Answer, Graph, GraphRequest};
use ironwire_web::{App, AppError, Config, Router, Server, State, post};

#[derive(Clone, SimpleObject)]
struct Book {
    title: String,
    year: i32,
}

/// What all queries share, such as a `Database`.
struct Books(Vec<Book>);

struct Query;

#[Object]
impl Query {
    /// An `AppError` reaches the client with its detail, and never with its cause.
    async fn book(&self, context: &Context<'_>, title: String) -> Result<Book, AppError> {
        let books = &context.data_unchecked::<Books>().0;
        books.iter().find(|it| it.title == title).cloned().ok_or_else(AppError::not_found)
    }

    /// A list costs what is in it, times how many there are.
    #[graphql(complexity = "first as usize * child_complexity")]
    async fn books(&self, context: &Context<'_>, #[graphql(validator(maximum = 50))] first: u32) -> Vec<Book> {
        context.data_unchecked::<Books>().0.iter().take(first as usize).cloned().collect()
    }
}

type Schema = Graph<Query, EmptyMutation>;

/// Take the user as an argument too, and give them to the resolvers with `request.data(user)`.
async fn graphql(State(graph): State<Schema>, request: GraphRequest) -> Answer {
    graph.run(request).await
}

fn app(books: Vec<Book>) -> App {
    let graph = Graph::new(Query, EmptyMutation).data(Books(books)).finish();
    Router::new().route("/graphql", post(graphql)).with_state(graph)
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    ironwire_web::init_logging();
    let emma = Book { title: "Emma".to_string(), year: 1815 };
    Server::new(app(vec![emma]), Config::from_env()?).run().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_test::TestClient;
    use serde_json::{Value, json};

    #[tokio::test]
    async fn a_query_and_its_limits() {
        let client = TestClient::new(app(vec![Book { title: "Emma".to_string(), year: 1815 }]));
        let ask = async |query: &str| client.post("/graphql").json(&json!({ "query": query })).send().await.json::<Value>();
        assert_eq!(ask("{ books(first: 5) { title year } }").await["data"]["books"], json!([{ "title": "Emma", "year": 1815 }]));
        assert_eq!(ask("{ book(title: \"Emma\") { year } }").await["data"]["book"]["year"], 1815);
        assert!(ask("{ book(title: \"Ulysses\") { year } }").await["errors"].is_array());
        // 5 times 50 times 1 is more than 200.
        let all = "{ a: books(first: 50) { title } b: books(first: 50) { title } c: books(first: 50) { title }
            d: books(first: 50) { title } e: books(first: 50) { title } }";
        assert!(ask(all).await["errors"].is_array());
    }
}
