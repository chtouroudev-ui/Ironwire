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
//! valid. `GET /health` and `GET /ready` come from the framework. `GET /docs` is a page
//! about these routes, and `GET /openapi.json` the same for programs.

mod entity;
mod handlers;
mod migration;

pub use migration::Migrator;

use ironwire_data::Database;
use ironwire_openapi::{Api, Document, Info, get};
use ironwire_web::{App, Router, StatusCode};

/// The application, whose state is its database.
pub fn app(db: Database) -> App {
    let (router, document) = routes();
    router
        .merge(document.json_route("/openapi.json"))
        .merge(document.page_route("/docs"))
        .ready_check(|db: Database| async move { db.ping().await })
        .with_state(db)
}

/// The routes, and the document that is made from them.
pub fn routes() -> (Router<Database>, Document) {
    const NONE: &str = "There is no such item.";
    const TAKEN: &str = "Another item has this SKU.";
    let (not_found, conflict) = (StatusCode::NOT_FOUND, StatusCode::CONFLICT);
    let items = get(handlers::list)
        .summary("Items by ID")
        .post(handlers::create)
        .summary("A new item")
        .status(StatusCode::CREATED)
        .error(conflict, TAKEN);
    let item = get(handlers::show)
        .summary("One item")
        .error(not_found, NONE)
        .put(handlers::replace)
        .summary("Changes an item")
        .error(not_found, NONE)
        .error(conflict, TAKEN)
        .delete(handlers::delete)
        .summary("Deletes an item")
        .status(StatusCode::NO_CONTENT)
        .error(not_found, NONE);
    let movements = get(handlers::movements)
        .summary("The newest 100 movements of an item")
        .error(not_found, NONE)
        .post(handlers::move_stock)
        .summary("Puts something in, or takes it out")
        .status(StatusCode::CREATED)
        .error(not_found, NONE)
        .error(conflict, "There are not enough of this item, or too many.");
    Api::new()
        .route("/items", items)
        .route("/items/:id", item)
        .route("/items/:id/movements", movements)
        .build(Info::new("Items", "1.0"))
}
