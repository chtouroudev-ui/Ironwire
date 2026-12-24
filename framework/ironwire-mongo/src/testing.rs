//! A database for one test.

use crate::{Mongo, MongoConfig};
use std::sync::atomic::{AtomicU32, Ordering};

/// An empty database on the server of `TEST_MONGODB_URL`. Tests can run at the same
/// time, each in its own.
pub struct TestDatabase {
    pub name: String,
    pub config: MongoConfig,
}

impl TestDatabase {
    /// # Panics
    ///
    /// If there is no such server.
    pub async fn create() -> TestDatabase {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let server = std::env::var("TEST_MONGODB_URL").expect("TEST_MONGODB_URL is not set: it is a MongoDB server whose user can make databases");
        let name = format!("test_{}_{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        // `mongodb://user:password@host/?authSource=admin`
        let (start, options) = server.split_once("/?").expect("TEST_MONGODB_URL has no `/?`");
        let config = MongoConfig { pool_size: 4, ..MongoConfig::new(format!("{start}/{name}?{options}")) };
        let test = TestDatabase { name, config };
        // One of a test that failed can have the same name.
        test.drop_database().await;
        test
    }

    /// Opens a pool of 4 connections.
    pub async fn connect(&self) -> Mongo {
        Mongo::connect(&self.config).await.expect("cannot connect")
    }

    async fn drop_database(&self) {
        let mongo = self.connect().await;
        mongo.run(|it| async move { it.drop().await }).await.expect("cannot drop the database");
        mongo.close().await;
    }

    /// Deletes the database. That of a test that fails stays, to look at.
    pub async fn remove(self) {
        self.drop_database().await;
    }
}
