//! Health in detail, version and settings, on an address of their own, for those who run it.
//!
//! Needs: ironwire-web, ironwire-manage, tokio; for the tests ironwire-test, serde_json.
//! Settings: MANAGEMENT_ADDRESS (127.0.0.1:8090), MANAGEMENT_TOKEN if others can reach that.

use ironwire_manage::{Health, Manage, ManageConfig};
use ironwire_web::{App, BoxError, Config, Router, Server, get};
use std::path::Path;

/// Whatever the application needs, such as `db.ping()`.
async fn disk() -> Result<(), BoxError> {
    if Path::new("/tmp").is_dir() { Ok(()) } else { Err("there is no /tmp".into()) }
}

async fn mail() -> Result<(), BoxError> {
    Err("nobody answers".into())
}

fn health() -> Health {
    // An optional one is shown, and the application is healthy without it.
    Health::new().check("disk", disk).optional("mail", mail)
}

fn manage(health: &Health) -> Manage {
    Manage::new("shop", env!("CARGO_PKG_VERSION")).health(health.clone()).setting("PAGE_SIZE", 50)
}

fn app(health: Health) -> App {
    // `/ready` of the application itself, for a load balancer, asks the same.
    Router::new().route("/", get(async || "hello")).ready_check(move |()| health.clone().ready()).with_state(())
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    let health = health();
    let running = manage(&health).start(ManageConfig::from_env()?).await?;
    Server::new(app(health), Config::from_env()?).run().await?;
    running.stop().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_test::TestClient;
    use serde_json::Value;

    #[tokio::test]
    async fn how_it_is() {
        let health = health();
        assert_eq!(TestClient::new(app(health.clone())).get("/ready").send().await.status(), 200);
        let manage = TestClient::new(manage(&health).app(&ManageConfig::default()).unwrap());
        let get = async |path: &str| manage.get(path).header("Host", "localhost").send().await;
        assert_eq!(get("/health").await.status(), 200);
        assert_eq!(get("/settings").await.json::<Value>()["PAGE_SIZE"], "50");
        assert_eq!(get("/info").await.json::<Value>()["name"], "shop");
    }
}
