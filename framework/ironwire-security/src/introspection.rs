//! Access tokens that only the authorization server can check: it is asked about
//! each (RFC 7662), and its answer is kept for a moment.

use crate::fetch::{FetchError, Http, check_url};
use crate::jwt::JwtError;
use crate::turns::{PATIENCE, Shares, Turns, per_address};
use crate::user::{AuthUser, is_bound, roles_in, scopes_in};
use ironwire_web::PeerAddr;
use ironwire_web::settings::{invalid, list, optional, required};
use oauth2::basic::{BasicErrorResponse, BasicRevocationErrorResponse, BasicTokenResponse, BasicTokenType};
use oauth2::{
    AccessToken, Client, ClientId, ClientSecret, EndpointNotSet, EndpointSet, ExtraTokenFields, IntrospectionUrl,
    RequestTokenError, StandardRevocableToken, StandardTokenIntrospectionResponse, TokenIntrospectionResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// How many requests can be with the server at once.
const MOST_REQUESTS: usize = 64;
/// How many answers to keep: about good tokens, and about others. Made-up ones
/// must not push out the good ones.
const MOST_GOOD: usize = 10_000;
const MOST_OTHERS: usize = 1_000;
/// How long to keep that there was no answer.
const FAILURE_TIME: Duration = Duration::from_secs(1);

/// Whom to ask about access tokens, and which to accept.
#[derive(Clone)]
pub struct IntrospectionConfig {
    /// `INTROSPECTION_URL`: the introspection endpoint.
    pub url: String,
    /// `INTROSPECTION_CLIENT_ID` and `INTROSPECTION_CLIENT_SECRET`: what this
    /// application says who it is, to be allowed to ask.
    pub client_id: String,
    pub client_secret: String,
    /// `INTROSPECTION_ISSUER`: who gives out the tokens. If an answer names
    /// another, the token is refused.
    pub issuer: String,
    /// `INTROSPECTION_AUDIENCE`: this application, as the issuer calls it in
    /// `aud`. An answer needs one of them, or a token for another service would
    /// be good here.
    pub audiences: Vec<String>,
    /// `INTROSPECTION_ROLES_CLAIM`: as `JwtConfig::roles_claim`. `roles`.
    pub roles_claim: String,
    /// `INTROSPECTION_CACHE_SECONDS`: how long to keep an answer, but never after
    /// the end of the token. A token that is taken back is good for as long. 10 s;
    /// 0 asks for each request.
    pub keep_for: Duration,
    /// `INTROSPECTIONS_PER_ADDRESS`: how many requests about tokens that one IP
    /// address, or one /64 network of IPv6, has sent can be with the server at
    /// once. 16; 0 is no limit, and the default behind a proxy, as
    /// `OidcConfig::sign_ins_per_address` says.
    pub per_address: usize,
}

/// Without the secret.
impl fmt::Debug for IntrospectionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = f.debug_struct("IntrospectionConfig");
        out.field("url", &self.url).field("client_id", &self.client_id).finish_non_exhaustive()
    }
}

impl IntrospectionConfig {
    pub fn new(
        url: impl Into<String>,
        client_id: impl Into<String>,
        client_secret: impl Into<String>,
        issuer: impl Into<String>,
        audience: impl Into<String>,
    ) -> IntrospectionConfig {
        IntrospectionConfig {
            url: url.into(),
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            issuer: issuer.into(),
            audiences: vec![audience.into()],
            roles_claim: "roles".to_string(),
            keep_for: Duration::from_secs(10),
            per_address: 16,
        }
    }

    /// The settings from environment variables; lists have commas.
    pub fn from_env() -> io::Result<IntrospectionConfig> {
        IntrospectionConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<IntrospectionConfig> {
        required(&variable, "INTROSPECTION_AUDIENCE")?;
        let new = IntrospectionConfig::new(
            required(&variable, "INTROSPECTION_URL")?,
            required(&variable, "INTROSPECTION_CLIENT_ID")?,
            required(&variable, "INTROSPECTION_CLIENT_SECRET")?,
            required(&variable, "INTROSPECTION_ISSUER")?,
            "",
        );
        Ok(IntrospectionConfig {
            audiences: list(&variable, "INTROSPECTION_AUDIENCE")?.unwrap_or_default(),
            roles_claim: optional(&variable, "INTROSPECTION_ROLES_CLAIM")?.unwrap_or(new.roles_claim),
            keep_for: optional(&variable, "INTROSPECTION_CACHE_SECONDS")?.map_or(new.keep_for, Duration::from_secs),
            per_address: per_address(&variable, "INTROSPECTIONS_PER_ADDRESS", new.per_address)?,
            ..new
        })
    }
}

/// What else the server says about a token.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Claims(Map<String, Value>);

impl ExtraTokenFields for Claims {}

type Answer = StandardTokenIntrospectionResponse<Claims, BasicTokenType>;
type Server<Url = EndpointNotSet> = Client<
    BasicErrorResponse,
    BasicTokenResponse,
    Answer,
    StandardRevocableToken,
    BasicRevocationErrorResponse,
    EndpointNotSet,
    EndpointNotSet,
    Url,
>;

/// A hash of a token. The token itself is not kept.
type Key = [u8; 32];
type Verdict = Result<AuthUser, JwtError>;

/// The last verdicts, each until its end.
#[derive(Default)]
struct Kept {
    verdicts: HashMap<Key, (Verdict, Instant)>,
    order: VecDeque<Key>,
}

impl Kept {
    fn get(&self, key: &Key) -> Option<Verdict> {
        self.verdicts.get(key).filter(|it| it.1 > Instant::now()).map(|it| it.0.clone())
    }

    fn insert(&mut self, most: usize, key: Key, verdict: Verdict, until: Instant) {
        if self.verdicts.insert(key, (verdict, until)).is_some() {
            return;
        }
        self.order.push_back(key);
        if self.order.len() > most
            && let Some(oldest) = self.order.pop_front()
        {
            self.verdicts.remove(&oldest);
        }
    }
}

/// Checks access tokens by asking the authorization server. Give it to
/// `Auth::with_introspection`.
#[derive(Clone)]
pub struct Introspector(Arc<Inner>);

struct Inner {
    config: IntrospectionConfig,
    http: Http,
    server: Server<EndpointSet>,
    turns: Turns,
    /// One request at a time for each token.
    asking: Arc<Shares<Key>>,
    good: Mutex<Kept>,
    others: Mutex<Kept>,
}

impl Introspector {
    /// Asks the server for nothing yet: the first token does.
    pub fn new(config: IntrospectionConfig) -> io::Result<Introspector> {
        check_url(&config.url).map_err(|it| invalid(format!("the introspection URL: {it}")))?;
        if config.issuer.is_empty() || config.client_id.is_empty() {
            return Err(invalid("introspection needs an issuer and a client ID"));
        }
        if config.audiences.is_empty() || config.audiences.iter().any(String::is_empty) {
            return Err(invalid("the audience of the tokens is empty"));
        }
        let url = IntrospectionUrl::new(config.url.clone()).map_err(io::Error::other)?;
        let server = <Server>::new(ClientId::new(config.client_id.clone()))
            .set_client_secret(ClientSecret::new(config.client_secret.clone()))
            .set_introspection_url(url);
        Ok(Introspector(Arc::new(Inner {
            http: Http::new()?,
            server,
            turns: Turns::new(MOST_REQUESTS, config.per_address),
            asking: Arc::default(),
            good: Mutex::default(),
            others: Mutex::default(),
            config,
        })))
    }

    fn kept(&self, key: &Key) -> Option<Verdict> {
        let [good, others] = [&self.0.good, &self.0.others];
        let get = |it: &Mutex<Kept>| it.lock().unwrap_or_else(|it| it.into_inner()).get(key);
        get(good).or_else(|| get(others))
    }

    pub(crate) async fn verify(&self, token: &str, peer: Option<PeerAddr>) -> Verdict {
        let key = Sha256::digest(token.as_bytes()).into();
        if let Some(verdict) = self.kept(&key) {
            return verdict;
        }
        // Whoever comes with the same token waits for the same answer.
        let wait = async {
            let asking = match self.0.config.keep_for.is_zero() {
                true => None,
                false => Some(self.0.asking.enter(key, 1).await),
            };
            match self.kept(&key) {
                Some(verdict) => Err(verdict),
                None => Ok((asking, self.0.turns.wait(peer, PATIENCE).await)),
            }
        };
        // One limit for both, or many could wait one after the other.
        let _turns = match tokio::time::timeout(PATIENCE, wait).await {
            Ok(Err(verdict)) => return verdict,
            Ok(Ok((asking, Some(turn)))) => (asking, turn),
            _ => return Err(JwtError::NoAnswer("too many tokens to ask about at once")),
        };
        let (verdict, keep_for) = self.ask(token).await;
        let until = Instant::now() + keep_for;
        let (kept, most) = match &verdict {
            Ok(_) => (&self.0.good, MOST_GOOD),
            Err(_) => (&self.0.others, MOST_OTHERS),
        };
        kept.lock().unwrap_or_else(|it| it.into_inner()).insert(most, key, verdict.clone(), until);
        verdict
    }

    /// The verdict, and how long it is good.
    async fn ask(&self, token: &str) -> (Verdict, Duration) {
        let config = &self.0.config;
        let token = AccessToken::new(token.to_string());
        let request = self.0.server.introspect(&token).set_token_type_hint("access_token");
        let answer = match request.request_async(&self.0.http).await {
            Ok(answer) => answer,
            // Not the error itself, which can have what the server sent.
            Err(error) => {
                let why = match error {
                    RequestTokenError::Request(FetchError::Request(it)) if it.is_timeout() => {
                        "the authorization server took too long to check a token"
                    }
                    RequestTokenError::Request(FetchError::Request(_)) => {
                        "the authorization server cannot be reached to check a token"
                    }
                    RequestTokenError::Request(_) => "the authorization server cannot check a token now",
                    RequestTokenError::ServerResponse(_) => {
                        "the authorization server does not let this application check tokens"
                    }
                    _ => "the authorization server sent no valid answer about a token",
                };
                return (Err(JwtError::NoAnswer(why)), FAILURE_TIME.min(config.keep_for));
            }
        };
        // Without an end, it is good for as long as the server says so.
        let left = answer.exp().map(|it| SystemTime::from(it).duration_since(SystemTime::now()).unwrap_or_default());
        let keep_for = left.map_or(config.keep_for, |it| it.min(config.keep_for));
        match self.judge(&answer, left) {
            Ok(user) => (Ok(user), keep_for),
            Err(error) => (Err(error), config.keep_for),
        }
    }

    fn judge(&self, answer: &Answer, left: Option<Duration>) -> Verdict {
        let config = &self.0.config;
        if !answer.active() {
            return Err(JwtError::Inactive);
        }
        // The server has checked these, or should have.
        if left.is_some_and(|it| it.is_zero()) {
            return Err(JwtError::Expired);
        }
        if answer.nbf().is_some_and(|it| SystemTime::from(it) > SystemTime::now() + Duration::from_secs(30)) {
            return Err(JwtError::NotYetValid);
        }
        if answer.iss().is_some_and(|it| it != config.issuer) {
            return Err(JwtError::Issuer);
        }
        if !answer.aud().is_some_and(|all| all.iter().any(|it| config.audiences.contains(it))) {
            return Err(JwtError::Audience);
        }
        if !matches!(answer.token_type(), None | Some(BasicTokenType::Bearer)) {
            return Err(JwtError::Claim("token_type"));
        }
        let Ok(Value::Object(claims)) = serde_json::to_value(answer) else { return Err(JwtError::Malformed) };
        if is_bound(&claims) {
            return Err(JwtError::Bound);
        }
        let subject = answer.sub().filter(|it| !it.is_empty()).ok_or(JwtError::Claim("sub"))?;
        let user = AuthUser::new(config.issuer.clone(), subject, roles_in(&claims, &config.roles_claim));
        Ok(user.with_scopes(scopes_in(&claims)).with_claims(claims).with_expires(answer.exp().map(SystemTime::from)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kept_verdict_has_an_end_and_a_limit() {
        let mut kept = Kept::default();
        let later = Instant::now() + Duration::from_secs(60);
        for number in 0..100 {
            kept.insert(10, [number; 32], Err(JwtError::Inactive), later);
            kept.insert(10, [number; 32], Err(JwtError::Inactive), later);
        }
        assert_eq!((kept.verdicts.len(), kept.order.len()), (10, 10));
        assert!(kept.get(&[99; 32]).is_some() && kept.get(&[90; 32]).is_some() && kept.get(&[89; 32]).is_none());
        kept.insert(10, [99; 32], Err(JwtError::Inactive), Instant::now());
        assert!(kept.get(&[99; 32]).is_none());
    }
}
