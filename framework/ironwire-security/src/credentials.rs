//! Access tokens for the application itself, to call another service: the
//! client credentials grant of OAuth 2.0.

use crate::fetch::{Http, check_url};
use http::{HeaderValue, StatusCode};
use ironwire_web::AppError;
use ironwire_web::settings::{invalid, list, optional, required};
use oauth2::basic::BasicClient;
use oauth2::{ClientId, ClientSecret, EndpointNotSet, EndpointSet, RequestTokenError, Scope, TokenResponse, TokenUrl};
use std::fmt;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// How to get access tokens for this application.
#[derive(Clone)]
pub struct CredentialsConfig {
    /// `CLIENT_TOKEN_URL`: the token endpoint of the authorization server.
    pub token_url: String,
    /// `CLIENT_ID`.
    pub client_id: String,
    /// `CLIENT_SECRET`.
    pub client_secret: String,
    /// `CLIENT_SCOPES`, with commas between them.
    pub scopes: Vec<String>,
    /// `CLIENT_AUDIENCE`: the service to call, for servers that want to know.
    pub audience: Option<String>,
}

/// Without the secret.
impl fmt::Debug for CredentialsConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = f.debug_struct("CredentialsConfig");
        out.field("token_url", &self.token_url).field("client_id", &self.client_id).finish_non_exhaustive()
    }
}

impl CredentialsConfig {
    /// The settings from environment variables.
    pub fn from_env() -> io::Result<CredentialsConfig> {
        CredentialsConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<CredentialsConfig> {
        Ok(CredentialsConfig {
            token_url: required(&variable, "CLIENT_TOKEN_URL")?,
            client_id: required(&variable, "CLIENT_ID")?,
            client_secret: required(&variable, "CLIENT_SECRET")?,
            scopes: list(&variable, "CLIENT_SCOPES")?.unwrap_or_default(),
            audience: optional(&variable, "CLIENT_AUDIENCE")?,
        })
    }
}

/// An access token. Its text is only in `secret` and `header`, and in no log.
#[derive(Clone)]
pub struct AccessToken(pub(crate) Arc<str>);

impl AccessToken {
    /// The token itself. Do not log it.
    pub fn secret(&self) -> &str {
        &self.0
    }

    /// The value of `Authorization`.
    pub fn header(&self) -> Result<HeaderValue, AppError> {
        let mut value = HeaderValue::try_from(format!("Bearer {}", self.0))
            .map_err(|_| AppError::internal("the access token cannot be in a header"))?;
        value.set_sensitive(true);
        Ok(value)
    }
}

impl fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccessToken(..)")
    }
}

/// Gets access tokens for this application, and keeps each one until shortly
/// before its end.
#[derive(Clone)]
pub struct ClientCredentials(Arc<Inner>);

struct Inner {
    http: Http,
    client: BasicClient<EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointSet>,
    config: CredentialsConfig,
    /// Locked while a new one is on its way, so that one request gets it for all.
    kept: Mutex<Kept>,
}

/// How long to give the same error, before the server is asked again.
const FAILURE_TIME: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Kept {
    /// With its end.
    token: Option<(AccessToken, Instant)>,
    /// When the last request failed, and why.
    failure: Option<(Instant, Arc<str>)>,
}

impl ClientCredentials {
    pub fn new(config: CredentialsConfig) -> io::Result<ClientCredentials> {
        check_url(&config.token_url).map_err(|it| invalid(format!("the token URL: {it}")))?;
        let url = TokenUrl::new(config.token_url.clone()).map_err(io::Error::other)?;
        let client = BasicClient::new(ClientId::new(config.client_id.clone()))
            .set_client_secret(ClientSecret::new(config.client_secret.clone()))
            .set_token_uri(url);
        Ok(ClientCredentials(Arc::new(Inner { http: Http::new()?, client, config, kept: Mutex::default() })))
    }

    /// A token that lasts another 30 seconds at least, unless the server gives
    /// shorter ones. 503 if there is none; whoever waited for the same request
    /// gets the same error, and so does who asks in the next second.
    pub async fn token(&self) -> Result<AccessToken, AppError> {
        let unavailable = |why: Arc<str>| AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause(why.to_string());
        let came_at = Instant::now();
        let mut kept = self.0.kept.lock().await;
        if let Some((token, until)) = &kept.token
            && *until > Instant::now()
        {
            return Ok(token.clone());
        }
        if let Some((failed_at, why)) = &kept.failure
            && (*failed_at >= came_at || failed_at.elapsed() < FAILURE_TIME)
        {
            return Err(unavailable(why.clone()));
        }
        let mut request = self.0.client.exchange_client_credentials();
        for scope in &self.0.config.scopes {
            request = request.add_scope(Scope::new(scope.clone()));
        }
        if let Some(audience) = &self.0.config.audience {
            request = request.add_extra_param("audience", audience.clone());
        }
        let asked_at = Instant::now();
        let answer = request.request_async(&self.0.http).await.map_err(|error| -> Arc<str> {
            // Not `error` itself, which has what the server sent.
            match error {
                RequestTokenError::Request(error) => error.to_string().into(),
                RequestTokenError::ServerResponse(_) => "the authorization server refused the client credentials".into(),
                _ => "the authorization server sent no valid token".into(),
            }
        });
        let answer = match answer {
            Ok(answer) => answer,
            Err(why) => {
                kept.failure = Some((Instant::now(), why.clone()));
                return Err(unavailable(why));
            }
        };
        kept.failure = None;
        let token = AccessToken(answer.access_token().secret().as_str().into());
        // One without an end is not kept, since nothing says how long it lasts.
        let lasts = answer.expires_in().unwrap_or_default().saturating_sub(Duration::from_secs(30));
        kept.token = Some((token.clone(), asked_at + lasts.min(Duration::from_secs(24 * 3600))));
        Ok(token)
    }

    /// Forgets the token, after a service has refused it.
    pub async fn forget(&self) {
        self.0.kept.lock().await.token = None;
    }
}
