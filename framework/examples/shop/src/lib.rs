//! Two sample services, each with a database of its own.
//!
//! `orders` accepts orders. It asks `stock` over HTTP whether there is enough,
//! writes the order, and publishes the event `orders.placed`:
//!
//! | Route | Answer |
//! |---|---|
//! | `POST /orders` with `{"sku": "tea", "quantity": 2}` | 201; 409 if there is not enough; 503 if `stock` is away |
//! | `GET /orders/:id` | 200, 404 |
//!
//! `stock` knows how many there are of each thing, and takes away what was
//! ordered when it hears of the event:
//!
//! | Route | Answer |
//! |---|---|
//! | `PUT /stock/:sku` with `{"quantity": 100}` | 200 |
//! | `GET /stock/:sku` | 200, 404 |
//!
//! Two orders at the same time can both see the last one. The quantity then goes
//! below 0, which says how many to order from the factory: no order is refused
//! after it was accepted.

pub mod orders;
pub mod stock;

use serde::{Deserialize, Serialize};

/// The event `orders.placed`. The two services agree on it.
#[derive(Debug, Serialize, Deserialize)]
pub struct OrderPlaced {
    pub order: i64,
    pub sku: String,
    pub quantity: i32,
}

/// The answer of `GET /stock/:sku`.
#[derive(Debug, Serialize, Deserialize)]
pub struct InStock {
    pub sku: String,
    pub quantity: i32,
}

/// Letters, digits, `-` and `_`, so that it fits into a path as it is.
fn is_sku(text: &str) -> bool {
    (1..=40).contains(&text.len()) && text.bytes().all(|it| it.is_ascii_alphanumeric() || it == b'-' || it == b'_')
}
