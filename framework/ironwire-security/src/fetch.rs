//! Requests to the identity provider.

use http::{HeaderValue, StatusCode, header};
use openidconnect::{AsyncHttpClient, HttpRequest, HttpResponse};
use reqwest::Url;
use std::fmt;
use std::io;
use std::pin::Pin;
use std::time::Duration;

/// The longest answer that is read.
const MAX_ANSWER: usize = 1 << 20;

/// Why a request to the identity provider failed. Its text holds no URL and
/// nothing of what was sent or received.
#[derive(Debug)]
pub(crate) enum FetchError {
    Url(&'static str),
    Request(reqwest::Error),
    TooLong,
    Status(StatusCode),
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FetchError::Url(what) => f.write_str(what),
            FetchError::Request(error) if error.is_timeout() => f.write_str("the identity provider took too long"),
            FetchError::Request(_) => f.write_str("the identity provider cannot be reached"),
            FetchError::TooLong => f.write_str("the answer of the identity provider is too long"),
            FetchError::Status(status) => write!(f, "the identity provider answered {}", status.as_u16()),
        }
    }
}

impl std::error::Error for FetchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            FetchError::Request(error) => Some(error),
            _ => None,
        }
    }
}

impl From<reqwest::Error> for FetchError {
    fn from(error: reqwest::Error) -> FetchError {
        FetchError::Request(error.without_url())
    }
}

/// `https`, or `http` to this machine for tests and development: over plain
/// HTTP, anyone on the way could replace the keys.
pub(crate) fn check_url(text: &str) -> Result<Url, FetchError> {
    let url = Url::parse(text).map_err(|_| FetchError::Url("the URL is not valid"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(FetchError::Url("the URL has a user or a password in it"));
    }
    let is_local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    match url.scheme() {
        "https" => Ok(url),
        "http" if is_local => Ok(url),
        _ => Err(FetchError::Url("the URL is not https, which only localhost can do without")),
    }
}

/// How long a request can take, with its answer.
pub(crate) const LONGEST: Duration = Duration::from_secs(10);

/// Follows no redirect, so that the provider's answers cannot send requests,
/// or the client secret, elsewhere.
#[derive(Clone, Debug)]
pub(crate) struct Http(reqwest::Client);

impl Http {
    pub fn new() -> io::Result<Http> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(LONGEST)
            .user_agent("ironwire-security")
            .build();
        client.map(Http).map_err(io::Error::other)
    }

    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, FetchError> {
        check_url(&request.uri().to_string())?;
        let mut answer = self.0.execute(request.try_into()?).await?;
        let mut response = HttpResponse::new(Vec::new());
        *response.status_mut() = answer.status();
        *response.headers_mut() = answer.headers().clone();
        while let Some(chunk) = answer.chunk().await? {
            if response.body().len() + chunk.len() > MAX_ANSWER {
                return Err(FetchError::TooLong);
            }
            response.body_mut().extend_from_slice(&chunk);
        }
        Ok(response)
    }

    pub async fn get(&self, url: &Url) -> Result<Vec<u8>, FetchError> {
        let mut request = HttpRequest::new(Vec::new());
        *request.uri_mut() = url.as_str().parse().map_err(|_| FetchError::Url("the URL is not valid"))?;
        request.headers_mut().insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        let response = self.send(request).await?;
        if response.status() != StatusCode::OK {
            return Err(FetchError::Status(response.status()));
        }
        Ok(response.into_body())
    }
}

impl<'c> AsyncHttpClient<'c> for Http {
    type Error = FetchError;
    type Future = Pin<Box<dyn Future<Output = Result<HttpResponse, FetchError>> + Send + 'c>>;

    fn call(&'c self, request: HttpRequest) -> Self::Future {
        Box::pin(async move {
            let response = self.send(request).await?;
            // It says nothing about the request, only that it cannot answer now.
            let status = response.status();
            if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
                return Err(FetchError::Status(status));
            }
            Ok(response)
        })
    }
}
