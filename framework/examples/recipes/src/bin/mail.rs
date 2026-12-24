//! An e-mail over SMTP.
//!
//! Needs: ironwire-web, ironwire-mail, serde, tokio; for the tests ironwire-test, serde_json, and
//! ironwire-mail with the feature `testing`.
//! Settings: SMTP_HOST, MAIL_FROM, SMTP_USER, SMTP_PASSWORD.

use ironwire_mail::{Mail, MailConfig, Mailer};
use ironwire_web::{App, AppError, Config, Json, Router, Server, State, StatusCode, post};
use serde::Deserialize;

#[derive(Deserialize)]
struct Invitation {
    name: String,
    email: String,
}

/// Never inside a transaction, which can be undone when a mail cannot. If it must not be lost
/// either, publish an event in the transaction, and send the mail in its handler (`events.rs`).
async fn invite(State(mailer): State<Mailer>, Json(it): Json<Invitation>) -> Result<StatusCode, AppError> {
    let mail = Mail::to((&*it.name, &*it.email)).subject("Come and see").text(format!("Dear {},\n\ncome.", it.name));
    // 400 if it is no address, 503 if the server is away.
    mailer.send(&mail).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn app(mailer: Mailer) -> App {
    Router::new().route("/invitations", post(invite)).with_state(mailer)
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    ironwire_web::init_logging();
    let mailer = Mailer::new(&MailConfig::from_env()?)?;
    Server::new(app(mailer), Config::from_env()?).run().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_mail::testing::TestMailbox;
    use ironwire_test::TestClient;
    use serde_json::json;

    #[tokio::test]
    async fn an_invitation() {
        let mailbox = TestMailbox::start().await;
        let client = TestClient::new(app(Mailer::new(&mailbox.config()).unwrap()));
        let invite = async |email: &str| {
            client.post("/invitations").json(&json!({ "name": "Ada", "email": email })).send().await.status()
        };
        assert_eq!(invite("ada@example.org").await, 204);
        assert_eq!(invite("no address").await, 400);
        let received = mailbox.received();
        assert_eq!(received.len(), 1);
        assert_eq!((received[0].to[0].as_str(), received[0].header("Subject")), ("ada@example.org", "Come and see"));
    }
}
