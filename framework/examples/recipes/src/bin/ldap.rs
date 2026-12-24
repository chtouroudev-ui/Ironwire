//! A sign-in with the names and passwords of an LDAP directory, with sessions.
//!
//! Needs: ironwire-web, ironwire-ldap, ironwire-security, serde, tokio; for the tests ironwire-test,
//! serde_json.
//! Settings: LDAP_URL, LDAP_USER_BASE, LDAP_BIND_DN, LDAP_BIND_PASSWORD, LDAP_GROUP_BASE, APP_URL.

use ironwire_ldap::{Directory, LdapConfig};
use ironwire_security::{Auth, AuthUser, MemoryStore, SessionConfig, Sessions};
use ironwire_web::{
    App, AppError, Config, FromRef, HeaderMap, IntoResponse, Json, Method, PeerAddr, Response, Router, Server, State,
    StatusCode, get, header, post,
};
use serde::Deserialize;

#[derive(Clone)]
struct Office {
    directory: Directory,
    sessions: Sessions,
}

impl FromRef<Office> for Auth {
    fn from_ref(office: &Office) -> Auth {
        Auth::new().with_sessions(office.sessions.clone())
    }
}

#[derive(Deserialize)]
struct SignIn {
    name: String,
    password: String,
}

async fn sign_in(
    State(office): State<Office>,
    peer: PeerAddr,
    method: Method,
    headers: HeaderMap,
    Json(form): Json<SignIn>,
) -> Result<Response, AppError> {
    let Some(person) = office.directory.sign_in(Some(peer), &form.name, &form.password).await? else {
        return Err(AppError::new(StatusCode::UNAUTHORIZED).with_detail("The name or the password is wrong."));
    };
    // The groups of the person become roles.
    let cookie = office.sessions.begin(&method, &headers, person.user()).await?;
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)], ()).into_response())
}

fn app(office: Office) -> App {
    Router::new()
        .route("/sign-in", post(sign_in))
        .route("/groups", get(async |user: AuthUser| user.roles().join(", ")))
        .with_state(office)
}

fn office(ldap: &LdapConfig, sessions: &SessionConfig) -> std::io::Result<Office> {
    Ok(Office { directory: Directory::new(ldap)?, sessions: Sessions::new(MemoryStore::default(), sessions)? })
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    ironwire_web::init_logging();
    let office = office(&LdapConfig::from_env()?, &SessionConfig::from_env()?)?;
    Server::new(app(office), Config::from_env()?).run().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_test::TestClient;
    use serde_json::json;

    #[tokio::test]
    #[ignore = "needs OpenLDAP: scripts/ldap.sh start"]
    async fn a_name_and_a_password() {
        let variable = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
        let password = variable("TEST_LDAP_PASSWORD");
        let ldap = LdapConfig {
            ca_file: Some(variable("TEST_LDAP_CA").into()),
            login: Some(("cn=app,dc=example,dc=org".to_string(), password.clone())),
            group_base: Some("ou=groups,dc=example,dc=org".to_string()),
            ..LdapConfig::new("ldap://localhost:55448", "ou=people,dc=example,dc=org")
        };
        let client = TestClient::new(app(office(&ldap, &SessionConfig::new("http://localhost")).unwrap()));
        let client = client.from_address("127.0.0.1:1000".parse().unwrap());
        let sign_in = async |password: &str| {
            client.post("/sign-in").json(&json!({ "name": "ada", "password": password })).send().await
        };
        assert_eq!(sign_in("wrong").await.status(), 401);
        let answer = sign_in(&format!("{password}-ada")).await;
        assert_eq!(answer.status(), 204);
        let cookie = answer.header("set-cookie").split(';').next().unwrap();
        assert_eq!(client.get("/groups").header("Cookie", cookie).send().await.text(), "admins, staff");
    }
}
