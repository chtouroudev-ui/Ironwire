//! For programs without async code.

use crate::{Answer, Call, Client, ClientConfig, ClientError};
use std::io;
use std::ops::Deref;
use tokio::runtime::{Builder, Runtime};

/// A `Client` that waits for each answer, for a program or a thread without
/// async code. It has a thread of its own for the connections.
///
/// **Not for async code**, such as a handler: `send` panics there, since it
/// would stop every other request of the thread. Use `Client`.
///
/// ```no_run
/// use ironwire_client::{BlockingClient, ClientConfig};
///
/// let client = BlockingClient::new(ClientConfig::new("http://localhost:8080")).unwrap();
/// match client.send(client.get("/items").query("page", 2)) {
///     Ok(answer) => println!("{}", answer.status()),
///     Err(error) => eprintln!("{error}"),
/// }
/// ```
pub struct BlockingClient {
    client: Client,
    /// None only while it is dropped.
    runtime: Option<Runtime>,
}

impl BlockingClient {
    pub fn new(config: ClientConfig) -> io::Result<BlockingClient> {
        let runtime = Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
        Ok(BlockingClient { client: Client::new(config)?, runtime: Some(runtime) })
    }

    /// Sends a request, and waits. Panics in async code.
    pub fn send(&self, call: Call) -> Result<Answer, ClientError> {
        self.runtime.as_ref().expect("it is there until the drop").block_on(call.send())
    }
}

/// To make the requests: `client.get("/items")`.
impl Deref for BlockingClient {
    type Target = Client;

    fn deref(&self) -> &Client {
        &self.client
    }
}

impl Drop for BlockingClient {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}
