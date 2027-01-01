//! Shared expenses of friends: who paid, and who owes whom. See the README.md beside it.

pub mod money;
mod pages;
mod store;

use ironwire_data::Database;
use ironwire_limits::{Rate, RateLimit};
use ironwire_security::{Auth, session_migrations};
use ironwire_sse::{Feed, FeedConfig};
use ironwire_web::{App, FromRef, Router, SafeHeaders, get, post};
use sea_orm_migration::prelude::*;
use std::sync::Arc;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    /// In order. One that has run anywhere never changes again: a new one follows it.
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        let mut all = session_migrations();
        all.push(Box::new(store::Tables));
        all
    }
}

#[derive(Clone)]
pub struct Desk {
    db: Database,
    auth: Auth,
    feed: Feed,
    /// Where the application is, for the links of invitations: `https://expenses.example`.
    url: Arc<str>,
}

impl Desk {
    /// The events are in memory, so this is for one instance.
    pub fn new(db: Database, auth: Auth, url: &str) -> Desk {
        let feed = Feed::new("groups", FeedConfig::default());
        Desk { db, auth, feed, url: url.trim_end_matches('/').into() }
    }
}

impl FromRef<Desk> for Auth {
    fn from_ref(desk: &Desk) -> Auth {
        desk.auth.clone()
    }
}

/// `sign_in` has `/login` and `/logout`: `Oidc::routes`.
pub fn app(desk: Desk, sign_in: Router<Desk>) -> App {
    let limit = RateLimit::new("pages", Rate::per_minute(120)).by_user(&desk.auth);
    Router::new()
        .route("/", get(pages::home))
        .route("/groups", post(pages::create_group))
        .route("/groups/:id", get(pages::group))
        .route("/groups/:id/events", get(pages::events))
        .route("/groups/:id/invitation", post(pages::renew_invitation))
        .route("/groups/:id/expenses", get(pages::new_expense).post(pages::add_expense))
        .route("/groups/:id/payments", post(pages::add_payment))
        .route("/groups/:id/entries/:entry/delete", post(pages::delete_entry))
        .route("/join/:invitation", get(pages::invited).post(pages::join))
        .route_layer(limit)
        .route("/app.css", get(pages::style))
        .route("/app.js", get(pages::script))
        .merge(sign_in)
        .on_error(pages::error)
        .ready_check(|desk: Desk| async move { desk.db.ping().await })
        .layer(SafeHeaders)
        .with_state(desk)
}
