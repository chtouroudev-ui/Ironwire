//! The client for programs without async code.

#![cfg(feature = "blocking")]

mod common;

use common::{Fake, say};
use ironwire_client::{BlockingClient, ClientConfig};
use tokio::runtime::Runtime;

#[test]
fn waits_for_the_answer() {
    let runtime = Runtime::new().unwrap();
    let fake = runtime.block_on(Fake::start([say(503, "", "")]));
    let client = BlockingClient::new(ClientConfig::new(&fake.url)).unwrap();
    for _ in 0..3 {
        assert_eq!(client.send(client.get("/")).unwrap().json::<String>().unwrap(), "fine");
    }
    assert_eq!(fake.count(), 4);
}

/// As its documentation says.
#[test]
fn panics_in_async_code() {
    let runtime = Runtime::new().unwrap();
    let task = runtime.spawn(async {
        let client = BlockingClient::new(ClientConfig::new("http://127.0.0.1:9")).unwrap();
        let _ = client.send(client.get("/"));
    });
    let error = runtime.block_on(task).unwrap_err();
    let message = error.into_panic();
    let message = message.downcast_ref::<String>().map(String::as_str).or(message.downcast_ref::<&str>().copied());
    assert!(message.unwrap().contains("runtime"), "{message:?}");
}
