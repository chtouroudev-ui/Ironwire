//! The schema, with its limits.

use crate::limits::{has_too_many, is_shallow, size};
use crate::request::{Answer, GraphRequest};
use async_graphql::parser::parse_query;
use async_graphql::{
    EmptySubscription, ErrorExtensionValues, ObjectType, Request, Response, Schema, SchemaBuilder, ServerError,
};
use ironwire_web::{AppError, StatusCode};
use std::any::Any;
use std::time::Duration;

/// What a graph is made of, until `finish`.
pub struct GraphBuilder<Q, M> {
    schema: SchemaBuilder<Q, M, EmptySubscription>,
    depth: usize,
    cost: usize,
    length: usize,
    limit: Duration,
    is_public: bool,
}

impl<Q: ObjectType + 'static, M: ObjectType + 'static> GraphBuilder<Q, M> {
    /// Something for all resolvers, which get it from `Context::data`, such as the database.
    /// One of each type.
    pub fn data<T: Any + Send + Sync>(mut self, data: T) -> Self {
        self.schema = self.schema.data(data);
        self
    }

    /// How deep fields can be in each other. 10.
    pub fn max_depth(mut self, depth: usize) -> Self {
        self.depth = depth;
        self
    }

    /// What a query can cost: 1 for each field, unless `#[graphql(complexity = "...")]` says
    /// something else, which each list should do. 200.
    pub fn max_cost(mut self, cost: usize) -> Self {
        self.cost = cost;
        self
    }

    /// How long the text of a query can be, in bytes. 20,000.
    pub fn max_length(mut self, bytes: usize) -> Self {
        self.length = bytes;
        self
    }

    /// How long a query can take. 20 s.
    pub fn time_limit(mut self, time: Duration) -> Self {
        self.limit = time;
        self
    }

    /// Lets clients ask for the schema, and helps them with names that are not quite right.
    /// Without this, only you know what there is, which hides it from nobody who tries for
    /// long: check rights in the resolvers.
    pub fn public_schema(mut self) -> Self {
        self.is_public = true;
        self
    }

    pub fn finish(self) -> Graph<Q, M> {
        let mut schema = self.schema.limit_complexity(self.cost).limit_depth(self.depth).limit_directives(8);
        if !self.is_public {
            schema = schema.disable_introspection().disable_suggestions();
        }
        Graph { schema: schema.finish(), cost: self.cost, length: self.length, limit: self.limit }
    }
}

/// A schema that answers queries. A clone is the same one.
pub struct Graph<Q, M> {
    schema: Schema<Q, M, EmptySubscription>,
    cost: usize,
    length: usize,
    limit: Duration,
}

impl<Q, M> Clone for Graph<Q, M> {
    fn clone(&self) -> Self {
        Graph { schema: self.schema.clone(), cost: self.cost, length: self.length, limit: self.limit }
    }
}

impl<Q: ObjectType + 'static, M: ObjectType + 'static> Graph<Q, M> {
    /// `EmptyMutation` is for a graph that changes nothing.
    #[expect(clippy::new_ret_no_self)]
    pub fn new(query: Q, mutation: M) -> GraphBuilder<Q, M> {
        GraphBuilder {
            schema: Schema::build(query, mutation, EmptySubscription),
            depth: 10,
            cost: 200,
            length: 20_000,
            limit: Duration::from_secs(20),
            is_public: false,
        }
    }

    /// The schema in the language of GraphQL, for a file that clients are made from.
    pub fn sdl(&self) -> String {
        self.schema.sdl()
    }

    /// Answers a query.
    ///
    /// An error of a resolver that is an `AppError` reaches the client with its detail and
    /// status. So does an `async_graphql::Error::new`, whose text you write for the client.
    /// Of any other, the client only hears that something went wrong, and the log has it.
    pub async fn run(&self, request: GraphRequest) -> Answer {
        let GraphRequest { inner, knows_kind } = request;
        let mut result = match self.check(inner) {
            Ok(request) => match tokio::time::timeout(self.limit, self.schema.execute(request)).await {
                Ok(result) => result,
                Err(_) => refused("The query takes too long."),
            },
            Err(refused) => *refused,
        };
        result.errors.iter_mut().for_each(hide);
        // Nothing here has written them for a client.
        result.http_headers.clear();
        Answer { result, knows_kind }
    }

    /// The limits that `async-graphql` does not have, or has too late.
    fn check(&self, mut request: Request) -> Result<Request, Box<Response>> {
        if request.query.len() > self.length {
            return Err(refused("The query is too long.").into());
        }
        if !is_shallow(&request.query) {
            return Err(refused("The query is nested too deep.").into());
        }
        // It says itself what is wrong with a query that it cannot read.
        let Ok(document) = parse_query(&request.query) else { return Ok(request) };
        if has_too_many(&document) {
            return Err(refused("The query has too many operations or fragments.").into());
        }
        let Some(size) = size(&document) else { return Err(refused("A fragment is in itself.").into()) };
        // Some fields may cost nothing, but not for the server that has to look at them.
        if size.fields > self.cost.saturating_mul(10) {
            return Err(refused("The query is too complex.").into());
        }
        request.set_parsed_query(document);
        Ok(request)
    }
}

fn refused(message: &str) -> Response {
    Response::from_errors(vec![ServerError::new(message, None)])
}

/// Leaves of an error what a client may know, and logs the rest.
fn hide(error: &mut ServerError) {
    // Without a source, `async-graphql` or the application has written it for the client.
    let Some(source) = error.source.take() else { return };
    let path = error.path.iter().map(|it| format!("{it:?}")).collect::<Vec<_>>().join("/");
    let internal = AppError::internal(std::mem::take(&mut error.message));
    let source = source.downcast_ref::<AppError>().unwrap_or(&internal);
    let status = source.status();
    if status.is_server_error() {
        let cause = source.cause().map(ToString::to_string).unwrap_or_default();
        tracing::error!(path, status = status.as_u16(), cause, "a resolver failed");
    }
    let known = source.detail().or(status.canonical_reason()).unwrap_or("Error");
    error.message = known.to_string();
    let extensions = error.extensions.get_or_insert_with(ErrorExtensionValues::default);
    extensions.set("status", status.as_u16());
    if status == StatusCode::UNPROCESSABLE_ENTITY {
        let fields = source.fields().iter().map(|it| async_graphql::Value::from(it.field.clone()));
        extensions.set("fields", async_graphql::Value::List(fields.collect()));
    }
}
