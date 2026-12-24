//! See which function holds the memory, and get a warning if something keeps growing.
//!
//! Needs: ironwire-web, ironwire-heap, ironwire-manage, ironwire-telemetry, tokio; for the tests ironwire-test.
//! Settings: MANAGEMENT_TOKEN (`openssl rand -hex 32`), and GROWTH_MEMORY_MB and others for the warning.

use ironwire_manage::{Manage, ManageConfig};
use ironwire_telemetry::{HttpLayer, Telemetry, watch};
use ironwire_web::{App, BoxError, Config, Router, Server, State, StatusCode, post};
use std::sync::{Arc, Mutex};

// Only in `main.rs`: a program has one allocator.
ironwire_heap::use_it!();

type Mails = Arc<Mutex<Vec<String>>>;

/// It leaks: nobody takes them out.
async fn write(State(mails): State<Mails>, text: String) -> StatusCode {
    mails.lock().unwrap().push(text);
    StatusCode::ACCEPTED
}

fn app(mails: Mails) -> App {
    Router::new().route("/mails", post(write)).layer(HttpLayer::new()).with_state(mails)
}

fn manage() -> Manage {
    // curl -H "Authorization: Bearer $MANAGEMENT_TOKEN" http://127.0.0.1:8090/heap
    Manage::new("mails", env!("CARGO_PKG_VERSION")).heap(ironwire_heap::profile)
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    let telemetry = Telemetry::start("mails")?;
    ironwire_heap::measure()?;
    let mails = Mails::default();
    // Whatever can grow and only you know. The warning can then name it.
    let of_them = mails.clone();
    let _watch = watch("mails to send", move || of_them.lock().unwrap().len());
    let running = manage().start(ManageConfig::from_env()?).await?;
    Server::new(app(mails), Config::from_env()?).run().await?;
    running.stop().await;
    telemetry.stop().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_test::TestClient;

    #[tokio::test]
    async fn it_says_who_holds_it() {
        let token = "0123456789abcdef0123456789abcdef";
        let config = ManageConfig { token: Some(token.into()), ..ManageConfig::default() };
        let manage = TestClient::new(manage().app(&config).unwrap());
        let heap = async || {
            let answer = manage.get("/heap").header("Authorization", &format!("Bearer {token}")).send().await;
            assert_eq!(answer.status(), 200, "{}", answer.text());
            answer.text().to_string()
        };
        heap().await;
        let app = TestClient::new(app(Mails::default()));
        for _ in 0..150 {
            assert_eq!(app.post("/mails").body(vec![b'a'; 200_000]).send().await.status(), 202);
        }
        let heap = heap().await;
        let grown = heap.split_once("What has grown since").unwrap().1;
        // It is the body as it has arrived: `write` keeps that, and no copy.
        // `debug = "line-tables-only"` has the file instead of the whole name.
        let is_there = ["ironwire_web::connection", "ironwire-web/src/connection.rs"].iter().any(|it| grown.contains(it));
        assert!(is_there, "{heap}");
    }
}
