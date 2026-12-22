//! The provider says that somebody has signed out there: OpenID Connect
//! Back-Channel Logout.

use crate::jwks::Keys;
use crate::jwt::{Expected, JwtError, verified};
use serde_json::{Map, Value};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const EVENT: &str = "http://schemas.openid.net/event/backchannel-logout";
/// How far apart the clocks may be.
const LEEWAY: Duration = Duration::from_secs(60);

/// Who has signed out.
#[derive(Debug, PartialEq)]
pub(crate) struct SignedOut {
    /// From this session at the provider (`sid`); everywhere if there is none.
    pub session: Option<String>,
    /// Who (`sub`). At least one of the two is there.
    pub subject: Option<String>,
    /// The ID of the token, which is good for this long.
    pub token: String,
    pub left: Duration,
}

/// Checks a logout token, and says whom it is about.
pub(crate) async fn read(keys: &Keys, issuer: &str, client: &str, token: &str) -> Result<SignedOut, JwtError> {
    let audiences = [client.to_string()];
    let (header, claims) = verified(keys, token, &Expected { issuer, audiences: &audiences, leeway: LEEWAY }).await?;
    // Old providers write JWT, or nothing. An access token has another type.
    if header.typ.is_some_and(|it| !["jwt", "logout+jwt"].contains(&&*it.to_ascii_lowercase())) {
        return Err(JwtError::Claim("typ"));
    }
    who(&claims, SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs())
}

fn who(claims: &Map<String, Value>, now: u64) -> Result<SignedOut, JwtError> {
    // An ID token has the same issuer and audience. It has a nonce, and not this
    // event.
    if claims.contains_key("nonce") {
        return Err(JwtError::Claim("nonce"));
    }
    if !claims.get("events").and_then(|it| it.get(EVENT)).is_some_and(Value::is_object) {
        return Err(JwtError::Claim("events"));
    }
    let time = |name| claims.get(name).and_then(Value::as_f64).map(|it| it as u64);
    if time("iat").ok_or(JwtError::Claim("iat"))? > now + LEEWAY.as_secs() {
        return Err(JwtError::NotYetValid);
    }
    let text = |name: &'static str| match claims.get(name) {
        None => Ok(None),
        Some(Value::String(text)) if !text.is_empty() => Ok(Some(text.clone())),
        Some(_) => Err(JwtError::Claim(name)),
    };
    let token = text("jti")?.ok_or(JwtError::Claim("jti"))?;
    let (session, subject) = (text("sid")?, text("sub")?);
    if session.is_none() && subject.is_none() {
        return Err(JwtError::Claim("sub"));
    }
    let left = time("exp").unwrap_or(now).saturating_sub(now).saturating_add(LEEWAY.as_secs());
    // Not longer than any clock can count.
    let left = Duration::from_secs(left.min(10 * 365 * 24 * 3600));
    Ok(SignedOut { session, subject, token, left })
}
