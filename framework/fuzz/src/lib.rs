//! What the targets share: an application with something of everything, and a way to give it bytes.

use ironwire_graphql::Graph;
use ironwire_web::*;
use ironwire_websocket::WebSocketUpgrade;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use std::sync::LazyLock;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex, split};
use tokio::runtime::{Builder, Runtime};

/// One of each kind that a field can be.
#[derive(Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct Fields {
    pub text: String,
    pub count: u32,
    pub less: i64,
    pub part: Option<f64>,
    pub is_so: bool,
    pub letter: Option<char>,
    pub kind: Option<Kind>,
    pub more: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    One,
    Two,
}

pub struct Root;

#[async_graphql::Object]
impl Root {
    async fn name(&self) -> &str {
        "root"
    }

    async fn sum(&self, a: i32, b: Option<i32>) -> i64 {
        i64::from(a) + i64::from(b.unwrap_or(1))
    }

    async fn all(&self, words: Vec<String>) -> Vec<String> {
        words
    }

    async fn root(&self) -> Root {
        Root
    }
}

fn app() -> App {
    let graph = Graph::new(Root, async_graphql::EmptyMutation).finish();
    Router::new()
        .route("/", get(async || "hello").post(async |body: Bytes| body))
        .route("/stream", post(async |body: Bytes| body).streamed(Duration::from_secs(20)))
        .route("/items/:id", get(async |Path(id): Path<u32>, Query(it): Query<Fields>| format!("{id} {it:?}")))
        .route("/names/:name/:more", get(async |Path(it): Path<(String, String)>| format!("{it:?}")))
        .route("/form", post(async |Form(it): Form<Fields>| Json(it)))
        .route("/json", post(async |Json(it): Json<Fields>| Json(it)))
        .route(
            "/graphql",
            post(move |request: ironwire_graphql::GraphRequest| {
                let graph = graph.clone();
                async move { graph.run(request).await }
            }),
        )
        .route(
            "/ws",
            get(async |upgrade: WebSocketUpgrade| {
                upgrade.max_message(1000).start(async |mut socket| {
                    while let Some(message) = socket.receive().await? {
                        socket.send(message).await?;
                    }
                    Ok(())
                })
            }),
        )
        .with_state(())
}

/// With small limits, so that they are reached.
pub fn config() -> Config {
    Config { access_log: false, max_body: 4 << 10, ..Config::default() }
}

pub static SERVER: LazyLock<Server> = LazyLock::new(|| Server::new(app(), config()));

/// With room for the longest query.
pub static GRAPHQL: LazyLock<Server> =
    LazyLock::new(|| Server::new(app(), Config { access_log: false, ..Config::default() }));

/// A server with files for its encryption, for HTTP/3.
pub fn with_tls(tls: &TlsConfig, config: Config) -> Server {
    Server::with_tls(app(), config, tls).unwrap()
}

/// Where time goes on by itself once everybody waits, so that no input has to wait for a limit.
pub fn runtime() -> Runtime {
    Builder::new_current_thread().enable_all().start_paused(true).build().unwrap()
}

/// Gives `pieces` to a connection, one after the other, and then its end. What comes back.
pub async fn talk(mut serve: impl AsyncFnMut(DuplexStream), pieces: &[&[u8]]) -> Vec<u8> {
    let (client, server) = duplex(64 << 10);
    let (mut from, mut to) = split(client);
    let write = async {
        for piece in pieces {
            // The server may have hung up.
            if to.write_all(piece).await.is_err() {
                break;
            }
            // It gets to see this piece alone.
            tokio::task::yield_now().await;
        }
        let _ = to.shutdown().await;
    };
    let read = async {
        let mut all = Vec::new();
        let _ = from.read_to_end(&mut all).await;
        all
    };
    tokio::join!(write, read, serve(server)).1
}

/// Cuts `bytes` at places that `cuts` says.
pub fn cut<'a>(mut bytes: &'a [u8], cuts: &[u8]) -> Vec<&'a [u8]> {
    let mut pieces = Vec::new();
    for size in cuts {
        let (piece, rest) = bytes.split_at(bytes.len().min(usize::from(*size) + 1));
        pieces.push(piece);
        bytes = rest;
    }
    pieces.push(bytes);
    pieces
}
