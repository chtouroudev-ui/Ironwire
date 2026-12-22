//! A sample application: the items of a shop, and what goes in and out of its
//! stock.
//!
//! | Route | Answer |
//! |---|---|
//! | `GET /items?after=0&limit=20` | 200, items by ID |
//! | `POST /items` | 201 and `Location`; 409 if the SKU is taken |
//! | `GET /items/:id` | 200, 404 |
//! | `PUT /items/:id` | 200, 404; 409 if the SKU is taken |
//! | `DELETE /items/:id` | 204, 404 |
//! | `GET /items/:id/movements` | 200, the newest 100; 404 |
//! | `POST /items/:id/movements` | 201; 404; 409 if there is not enough stock |
//!
//! Errors are `application/problem+json`; a 422 lists each field that is not
//! valid. `GET /health` and `GET /ready` come from the framework.

mod entity;
mod handlers;
mod migration;

pub use migration::Migrator;

use ironwire_data::Database;
use ironwire_web::{App, Router, get};

/// The application, whose state is its database.
pub fn app(db: Database) -> App {
    Router::new()
        .route("/items", get(handlers::list).post(handlers::create))
        .route("/items/:id", get(handlers::show).put(handlers::replace).delete(handlers::delete))
        .route("/items/:id/movements", get(handlers::movements).post(handlers::move_stock))
        .ready_check(|db: Database| async move { db.ping().await })
        .with_state(db)
}
