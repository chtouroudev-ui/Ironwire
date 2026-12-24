//! A database for one test.

use crate::{DataConfig, Database};
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection};
use std::sync::atomic::{AtomicU32, Ordering};

/// An empty database on the server of `TEST_DATABASE_URL`, whose user must be
/// allowed to create one. Tests can run at the same time, each in its own.
pub struct TestDatabase {
    server: String,
    pub name: String,
    pub config: DataConfig,
}

impl TestDatabase {
    /// # Panics
    ///
    /// If it cannot be created.
    pub async fn create() -> TestDatabase {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let server = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL is not set: it is a PostgreSQL server whose user can make databases");
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("test_{}_{count}", std::process::id());
        let (start, _) = server.rsplit_once('/').expect("TEST_DATABASE_URL has no database");
        let config = DataConfig { pool_size: 4, ..DataConfig::new(format!("{start}/{name}")) };
        let test = TestDatabase { server, name, config };
        // One of a test that failed can have the same name.
        test.admin(&format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", test.name)).await;
        test.admin(&format!("CREATE DATABASE {}", test.name)).await;
        test
    }

    /// Opens a pool of 4 connections.
    pub async fn connect(&self) -> Database {
        Database::connect(&self.config).await.expect("cannot connect")
    }

    /// Runs a statement on the server, outside this database.
    pub async fn admin(&self, statement: &str) {
        let mut connection = PgConnection::connect(&self.server).await.expect("cannot connect to the server");
        // It comes from a test.
        connection.execute(AssertSqlSafe(statement.to_string())).await.expect("the statement failed");
        connection.close().await.expect("cannot close the connection");
    }

    /// Deletes the database. That of a test that fails stays, to look at.
    pub async fn remove(self) {
        self.admin(&format!("DROP DATABASE {} WITH (FORCE)", self.name)).await;
    }
}
