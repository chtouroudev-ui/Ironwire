//! Access tokens that are signed JWTs (RFC 7519), checked as RFC 8725 asks.

use crate::fetch::{Http, check_url};
use crate::jwks::{KeyCache, Keys, KeysError};
use crate::user::{AuthUser, is_bound, roles_in, scopes_in};
use ironwire_web::settings::{invalid, list, optional, required};
use jsonwebtoken::errors::ErrorKind;
use jsonwebtoken::{Header, Validation, decode, decode_header};
use openidconnect::core::CoreJwsSigningAlgorithm;
use serde_json::{Map, Value};
use std::fmt;
use std::io;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

/// How a token may be signed. There is no `none` and no HMAC: with a public
/// key, a token that uses it as an HMAC secret would look right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Algorithm {
    RS256,
    RS384,
    RS512,
    PS256,
    PS384,
    PS512,
    ES256,
    ES384,
    EdDSA,
}

impl Algorithm {
    const ALL: [(&'static str, Algorithm, jsonwebtoken::Algorithm, CoreJwsSigningAlgorithm); 9] = {
        use CoreJwsSigningAlgorithm as Core;
        use jsonwebtoken::Algorithm as Jwt;
        [
            ("RS256", Algorithm::RS256, Jwt::RS256, Core::RsaSsaPkcs1V15Sha256),
            ("RS384", Algorithm::RS384, Jwt::RS384, Core::RsaSsaPkcs1V15Sha384),
            ("RS512", Algorithm::RS512, Jwt::RS512, Core::RsaSsaPkcs1V15Sha512),
            ("PS256", Algorithm::PS256, Jwt::PS256, Core::RsaSsaPssSha256),
            ("PS384", Algorithm::PS384, Jwt::PS384, Core::RsaSsaPssSha384),
            ("PS512", Algorithm::PS512, Jwt::PS512, Core::RsaSsaPssSha512),
            ("ES256", Algorithm::ES256, Jwt::ES256, Core::EcdsaP256Sha256),
            ("ES384", Algorithm::ES384, Jwt::ES384, Core::EcdsaP384Sha384),
            ("EdDSA", Algorithm::EdDSA, Jwt::EdDSA, Core::EdDsa),
        ]
    };

    fn row(self) -> &'static (&'static str, Algorithm, jsonwebtoken::Algorithm, CoreJwsSigningAlgorithm) {
        Self::ALL.iter().find(|it| it.1 == self).expect("every algorithm has a row")
    }

    pub(crate) fn for_tokens(self) -> jsonwebtoken::Algorithm {
        self.row().2
    }

    pub(crate) fn for_sign_in(self) -> CoreJwsSigningAlgorithm {
        self.row().3.clone()
    }
}

impl FromStr for Algorithm {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Algorithm, &'static str> {
        let row = Self::ALL.iter().find(|it| it.0 == text);
        row.map(|it| it.1).ok_or("not a signature algorithm with a public key, such as RS256 or ES256")
    }
}

/// Which access tokens to accept.
#[derive(Clone, Debug)]
pub struct JwtConfig {
    /// `JWT_ISSUER`: the exact `iss` of the tokens.
    pub issuer: String,
    /// `JWT_AUDIENCE`: this application, as the issuer calls it in `aud`. A
    /// token needs one of them. Not the client ID of a sign-in: ID tokens have
    /// that one, and would pass for access tokens.
    pub audiences: Vec<String>,
    /// `JWT_JWKS_URL`: where the issuer publishes its keys.
    pub jwks_url: String,
    /// `JWT_ALGORITHMS`: the only ones allowed, whatever a token says. RS256.
    pub algorithms: Vec<Algorithm>,
    /// `JWT_ROLES_CLAIM`: the claim with the roles, a list or a text with
    /// spaces. `roles`; for Keycloak, `realm_access.roles`.
    pub roles_claim: String,
    /// `JWT_LEEWAY_SECONDS`: how far apart the clocks may be. 30 s.
    pub leeway: Duration,
    /// How long the keys are kept.
    pub keys: KeyCache,
}

impl JwtConfig {
    pub fn new(issuer: impl Into<String>, audience: impl Into<String>, jwks_url: impl Into<String>) -> JwtConfig {
        JwtConfig {
            issuer: issuer.into(),
            audiences: vec![audience.into()],
            jwks_url: jwks_url.into(),
            algorithms: vec![Algorithm::RS256],
            roles_claim: "roles".to_string(),
            leeway: Duration::from_secs(30),
            keys: KeyCache::default(),
        }
    }

    /// The settings from environment variables. Those of the issuer, the
    /// audience and the keys have to be set; lists have commas.
    pub fn from_env() -> io::Result<JwtConfig> {
        JwtConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<JwtConfig> {
        let new = JwtConfig::new(required(&variable, "JWT_ISSUER")?, "", required(&variable, "JWT_JWKS_URL")?);
        required(&variable, "JWT_AUDIENCE")?;
        Ok(JwtConfig {
            audiences: list(&variable, "JWT_AUDIENCE")?.unwrap_or_default(),
            algorithms: list(&variable, "JWT_ALGORITHMS")?.unwrap_or(new.algorithms),
            roles_claim: optional(&variable, "JWT_ROLES_CLAIM")?.unwrap_or(new.roles_claim),
            leeway: optional(&variable, "JWT_LEEWAY_SECONDS")?.map_or(new.leeway, Duration::from_secs),
            ..new
        })
    }
}

/// Why a token is refused. The client is only told that it is.
#[derive(Clone, Debug)]
pub(crate) enum JwtError {
    Malformed,
    Algorithm,
    UnknownKey,
    Signature,
    Expired,
    NotYetValid,
    Issuer,
    Audience,
    /// It lacks a claim that it has to have.
    Claim(&'static str),
    /// The authorization server says that it is not good, or not any more.
    Inactive,
    /// Its sender has to prove more than that they have it, which is not checked
    /// here.
    Bound,
    /// It may be right, but the authorization server did not say so.
    NoAnswer(&'static str),
    /// It may be right, but there are no keys to check it with.
    NoKeys(KeysError),
}

impl fmt::Display for JwtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            JwtError::Malformed => "the token is not a JWT",
            JwtError::Algorithm => "the token has an algorithm that is not allowed for its key",
            JwtError::UnknownKey => "the token names a key that the issuer does not have",
            JwtError::Signature => "the signature of the token is wrong",
            JwtError::Expired => "the token has expired",
            JwtError::NotYetValid => "the token is not valid yet",
            JwtError::Issuer => "the token has another issuer",
            JwtError::Audience => "the token is for another audience",
            JwtError::Claim(name) => return write!(f, "the token has no valid claim {name}"),
            JwtError::Inactive => "the token is not active, says the authorization server",
            JwtError::Bound => "the token is bound to a key or a certificate of its sender (cnf)",
            JwtError::NoAnswer(why) => why,
            JwtError::NoKeys(error) => return error.fmt(f),
        })
    }
}

impl std::error::Error for JwtError {}

fn refused(kind: &ErrorKind) -> JwtError {
    match kind {
        ErrorKind::ExpiredSignature => JwtError::Expired,
        ErrorKind::ImmatureSignature => JwtError::NotYetValid,
        ErrorKind::InvalidIssuer => JwtError::Issuer,
        ErrorKind::InvalidAudience => JwtError::Audience,
        ErrorKind::InvalidSignature => JwtError::Signature,
        ErrorKind::InvalidAlgorithm | ErrorKind::InvalidAlgorithmName | ErrorKind::UnsupportedAlgorithm => {
            JwtError::Algorithm
        }
        ErrorKind::MissingRequiredClaim(name) | ErrorKind::InvalidClaimFormat(name) => {
            let names = ["exp", "nbf", "iss", "aud", "sub"];
            JwtError::Claim(names.into_iter().find(|it| it == name).unwrap_or("it needs"))
        }
        _ => JwtError::Malformed,
    }
}

/// Checks access tokens. Give it to `Auth::with_jwt`.
#[derive(Clone)]
pub struct JwtVerifier(Arc<Verifier>);

struct Verifier {
    config: JwtConfig,
    keys: Keys,
}

impl JwtVerifier {
    /// Asks the issuer for nothing yet: the first token does.
    pub fn new(config: JwtConfig) -> io::Result<JwtVerifier> {
        if config.issuer.is_empty() {
            return Err(invalid("the issuer of the tokens is empty"));
        }
        if config.audiences.is_empty() || config.audiences.iter().any(String::is_empty) {
            return Err(invalid("the audience of the tokens is empty"));
        }
        if config.algorithms.is_empty() {
            return Err(invalid("no algorithm is allowed for the tokens"));
        }
        let url = check_url(&config.jwks_url).map_err(|it| invalid(format!("the JWKS URL: {it}")))?;
        let keys = Keys::new(Http::new()?, url, config.algorithms.clone(), config.keys);
        Ok(JwtVerifier(Arc::new(Verifier { config, keys })))
    }

    pub(crate) async fn verify(&self, token: &str) -> Result<AuthUser, JwtError> {
        let config = &self.0.config;
        let expected = Expected { issuer: &config.issuer, audiences: &config.audiences, leeway: config.leeway };
        let (_, claims) = verified(&self.0.keys, token, &expected).await?;
        if is_bound(&claims) {
            return Err(JwtError::Bound);
        }
        let subject = claims.get("sub").and_then(Value::as_str).filter(|it| !it.is_empty());
        let subject = subject.ok_or(JwtError::Claim("sub"))?.to_string();
        let roles = roles_in(&claims, &config.roles_claim);
        let user = AuthUser::new(config.issuer.clone(), subject, roles).with_scopes(scopes_in(&claims));
        let expires = claims.get("exp").and_then(Value::as_f64).and_then(|it| Duration::try_from_secs_f64(it).ok());
        let expires = expires.and_then(|it| UNIX_EPOCH.checked_add(it.saturating_add(config.leeway)));
        Ok(user.with_claims(claims).with_expires(expires))
    }
}

/// What every token of an issuer has to say.
pub(crate) struct Expected<'a> {
    pub issuer: &'a str,
    /// It needs one of them.
    pub audiences: &'a [String],
    pub leeway: Duration,
}

/// The claims of a token that the issuer has signed for one of the audiences, and
/// that has begun and has an end.
pub(crate) async fn verified(
    keys: &Keys,
    token: &str,
    expected: &Expected<'_>,
) -> Result<(Header, Map<String, Value>), JwtError> {
    // What the token says of itself is only used to find the key. It has no say
    // in the algorithm: `validation` has those that fit the key.
    let header = decode_header(token).map_err(|it| refused(it.kind()))?;
    if header.crit.is_some() {
        return Err(JwtError::Malformed);
    }
    let id = header.kid.as_deref();
    let mut set = keys.current().await.map_err(JwtError::NoKeys)?;
    if set.find(id).is_none() {
        // Perhaps the issuer has a new key.
        set = keys.newer_than(&set).await.ok_or(JwtError::UnknownKey)?;
    }
    let key = set.find(id).ok_or(JwtError::UnknownKey)?;
    let mut validation = Validation::new(key.algorithms[0]);
    validation.algorithms = key.algorithms.clone();
    validation.leeway = expected.leeway.as_secs();
    validation.validate_nbf = true;
    validation.set_required_spec_claims(&["exp", "iss", "aud"]);
    validation.set_issuer(&[expected.issuer]);
    validation.set_audience(expected.audiences);
    let claims = decode::<Map<String, Value>>(token, &key.key, &validation).map_err(|it| refused(it.kind()))?.claims;
    // The library takes a list with the right issuer in it. RFC 7519 has no
    // lists there.
    if claims.get("iss").and_then(Value::as_str) != Some(expected.issuer) {
        return Err(JwtError::Issuer);
    }
    Ok((header, claims))
}
