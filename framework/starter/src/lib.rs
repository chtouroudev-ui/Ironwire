//! The routes, and the changes of the database.

mod note;

use ironwire_data::Database;
use ironwire_web::{App, Router, SafeHeaders, get};
use sea_orm_migration::prelude::*;

/// The application, whose state is its database.
pub fn app(db: Database) -> App {
    Router::new()
        .route("/notes", get(note::list).post(note::create))
        .route("/notes/:id", get(note::show).put(note::replace).delete(note::delete))
        .ready_check(|db: Database| async move { db.ping().await })
        .layer(SafeHeaders)
        .with_state(db)
}

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    /// In order. One that has run anywhere never changes again: a new one
    /// follows it.
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(note::CreateNotes)]
    }
}
