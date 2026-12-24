//! From and to HTTP.

use async_graphql::{Request, Response as Result};
use ironwire_web::{AppError, FromRequest, HeaderValue, IntoResponse, Json, StatusCode, header};
use std::any::Any;

/// The kind of an answer for clients that know it.
const GRAPHQL: &str = "application/graphql-response+json";

/// One query with its variables, from a POST with JSON.
///
/// No other kind of body will do. So a page of another site cannot send one with the cookies
/// of a user: a browser asks first whether it may send JSON.
#[derive(Debug)]
pub struct GraphRequest {
    pub(crate) inner: Request,
    pub(crate) knows_kind: bool,
}

impl GraphRequest {
    /// Something for the resolvers of this request, which get it from `Context::data`, such
    /// as the user. One of each type.
    pub fn data<T: Any + Send + Sync>(mut self, data: T) -> GraphRequest {
        self.inner = self.inner.data(data);
        self
    }

    /// The text of the query, as the client has written it.
    pub fn query(&self) -> &str {
        &self.inner.query
    }
}

impl<S: Sync> FromRequest<S> for GraphRequest {
    type Rejection = AppError;

    const TAKES_BODY: bool = true;

    async fn from_request(
        request: &mut ironwire_web::Request,
        state: &S,
    ) -> std::result::Result<GraphRequest, AppError> {
        let accept = request.headers().get_all(header::ACCEPT);
        let knows_kind = accept.iter().any(|it| it.to_str().is_ok_and(|it| it.contains(GRAPHQL)));
        let Json(inner) = Json::<Request>::from_request(request, state).await?;
        Ok(GraphRequest { inner, knows_kind })
    }
}

/// What a query gives.
#[derive(Debug)]
pub struct Answer {
    pub(crate) result: Result,
    pub(crate) knows_kind: bool,
}

impl IntoResponse for Answer {
    fn into_response(self) -> ironwire_web::Response {
        // An error of a field has the path to it: that query was good, and has run.
        let is_refused = self.result.errors.iter().any(|it| it.path.is_empty());
        let mut response = Json(&self.result).into_response();
        // Others only know 200, and look for `errors`.
        if self.knows_kind {
            response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(GRAPHQL));
            if is_refused {
                *response.status_mut() = StatusCode::BAD_REQUEST;
            }
        }
        response
    }
}
