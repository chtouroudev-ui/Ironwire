//! The way to the server.

use crate::{SearchConfig, SearchError};
use ironwire_web::settings::invalid;
use opensearch::OpenSearch;
use opensearch::auth::Credentials;
use opensearch::cert::{Certificate, CertificateValidation};
use opensearch::http::response::Response;
use opensearch::http::transport::{SingleNodeConnectionPool, TransportBuilder};
use serde_json::Value;
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::time::timeout;

/// The way to the server. A clone is the same one.
#[derive(Clone)]
pub struct Search {
    client: OpenSearch,
    turns: Arc<Semaphore>,
    limit: Duration,
}

impl Search {
    /// Reads the certificates, and does not ask the server yet: see `check`.
    pub fn new(config: &SearchConfig) -> io::Result<Search> {
        let url = config.check()?;
        // No proxy: it is the service of this application, and a variable that is set for
        // something else should not send its data elsewhere.
        let mut builder = TransportBuilder::new(SingleNodeConnectionPool::new(url)).disable_proxy();
        builder = builder.timeout(config.timeout);
        if let Some((user, password)) = &config.login {
            builder = builder.auth(Credentials::Basic(user.clone(), password.clone()));
        }
        if let Some(file) = &config.ca_file {
            let text = std::fs::read(file).map_err(|error| invalid(format!("SEARCH_CA_FILE: {error}")))?;
            let certificate = Certificate::from_pem(&text).map_err(|_| invalid("SEARCH_CA_FILE has no certificate"))?;
            builder = builder.cert_validation(CertificateValidation::Full(certificate));
        }
        let transport = builder.build().map_err(|error| invalid(format!("the search client: {error}")))?;
        Ok(Search {
            client: OpenSearch::new(transport),
            turns: Arc::new(Semaphore::new(config.connections)),
            limit: config.timeout,
        })
    }

    /// Whether the server answers and takes the password. For a health check.
    pub async fn check(&self) -> Result<(), SearchError> {
        self.ask(self.client.info().send(), &[]).await.map(drop)
    }

    /// The client itself, for all that `Index` does not do. It has neither the limit on how
    /// many at once nor the errors of this crate, and its answers can have a status that is
    /// an error.
    pub fn client(&self) -> &OpenSearch {
        &self.client
    }

    /// Sends a request in its turn. An error with one of the statuses `fine` is an answer.
    pub(crate) async fn ask(
        &self,
        request: impl Future<Output = Result<Response, opensearch::Error>>,
        fine: &[u16],
    ) -> Result<(u16, Value), SearchError> {
        let work = async {
            let _turn = timeout(self.limit / 2, self.turns.acquire()).await.map_err(|_| SearchError::Busy)?;
            let response = request.await.map_err(|error| match error.is_json() {
                true => SearchError::Form("a document cannot be written as JSON".to_string()),
                false => SearchError::Unreachable,
            })?;
            let status = response.status_code().as_u16();
            let body = response.bytes().await.map_err(|_| SearchError::Unreachable)?;
            let body = serde_json::from_slice(&body);
            if (200..300).contains(&status) || fine.contains(&status) {
                let body = body.map_err(|_| SearchError::Form("the answer is no JSON".to_string()))?;
                return Ok((status, body));
            }
            let name = body.as_ref().ok().and_then(|it: &Value| it["error"]["type"].as_str());
            Err(SearchError::refused(status, name))
        };
        timeout(self.limit, work).await.unwrap_or(Err(SearchError::Unreachable))
    }
}
