//! The demo application of server/src/app.rt, written with ironwire-web. The
//! load tests run both.
//!
//! Usage: demo   (its settings are the variables of `Config`)

use ironwire_web::{AppError, Bytes, Config, Json, Path, Query, Router, Server, get, post};
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
struct User {
    id: u64,
}

#[derive(Deserialize)]
struct Search {
    q: String,
}

async fn user(Path(id): Path<u64>) -> Json<User> {
    Json(User { id })
}

async fn search(Query(search): Query<Search>) -> Result<String, AppError> {
    Ok(format!("q decodes to {} bytes\n", search.q.len()))
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    ironwire_web::init_logging();
    let app = Router::new()
        .route("/", get(async || "Ironwire: HTTP parsing and routing proven in Rattle.\n"))
        // As the server says it, instead of the framework's own.
        .route("/health", get(async || "ok\n"))
        .route("/users/:id", get(user))
        .route("/echo", post(async |body: Bytes| body))
        .route("/search", get(search))
        .with_state(());
    #[cfg(feature = "tls")]
    if let Some(tls) = ironwire_web::TlsConfig::from_env()? {
        return Server::with_tls(app, Config::from_env()?, &tls)?.run().await;
    }
    Server::new(app, Config::from_env()?).run().await
}
