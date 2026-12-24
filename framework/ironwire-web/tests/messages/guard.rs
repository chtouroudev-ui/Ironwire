//! The guard of a `std::sync::Mutex` over an `.await`.
use ironwire_web::{Router, State, get};
use std::sync::{Arc, Mutex};

async fn count(State(count): State<Arc<Mutex<u64>>>) -> String {
    let mut count = count.lock().unwrap();
    *count += 1;
    std::future::ready(()).await;
    count.to_string()
}

fn main() {
    Router::new().route("/", get(count)).with_state(Arc::default());
}
