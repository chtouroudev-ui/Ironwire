//! A database for one test.

use crate::{DataConfig, Database};
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection};
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// An empty database on the server of `TEST_DATABASE_URL`, whose user must be
/// allowed to create one. Tests can run at the same time, each in its own.
pub struct TestDatabase {
    server: String,
    /// Whether `connect_bound` has made a user.
    is_bound: AtomicBool,
    pub name: String,
    pub config: DataConfig,
}

impl TestDatabase {
    /// # Panics
    ///
    /// If it cannot be created.
    pub async fn create() -> TestDatabase {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let server = std::env::var("TEST_DATABASE_URL")
            .expect("TEST_DATABASE_URL is not set: it is a PostgreSQL server whose user can make databases");
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("test_{}_{count}", std::process::id());
        let (start, _) = server.rsplit_once('/').expect("TEST_DATABASE_URL has no database");
        let config = DataConfig { pool_size: 4, ..DataConfig::new(format!("{start}/{name}")) };
        let test = TestDatabase { server, is_bound: AtomicBool::new(false), name, config };
        // One of a test that failed can have the same name.
        test.admin(&format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", test.name)).await;
        test.admin(&format!("CREATE DATABASE {}", test.name)).await;
        test
    }

    /// Opens a pool of 4 connections.
    pub async fn connect(&self) -> Database {
        Database::connect(&self.config).await.expect("cannot connect")
    }

    /// Opens a pool of 4 connections of another user, who can read and change all tables that are there now, and is bound by
    /// row-level security. The user of `TEST_DATABASE_URL` is often a superuser, who is not, and has to be allowed to create
    /// users. Call it once, after the migrations.
    pub async fn connect_bound(&self) -> Database {
        let name = format!("{}_bound", self.name);
        self.admin(&format!("DROP ROLE IF EXISTS {name}")).await;
        // It lasts as long as the test, and can do nothing outside this database.
        let password = format!("{:032x}", RandomState::new().hash_one(&name));
        self.is_bound.store(true, Ordering::Relaxed);
        self.admin(&format!("CREATE ROLE {name} LOGIN PASSWORD '{password}'")).await;
        let mut connection = PgConnection::connect(&self.config.url).await.expect("cannot connect");
        let grant = format!(
            "GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO {name};
            GRANT USAGE ON ALL SEQUENCES IN SCHEMA public TO {name}"
        );
        connection.execute(AssertSqlSafe(grant)).await.expect("cannot grant");
        let options = PgConnectOptions::from_str(&self.config.url).expect("the URL is good");
        let (host, port) = (options.get_host().to_string(), options.get_port());
        let url = format!("postgres://{name}:{password}@{host}:{port}/{}", self.name);
        connection.close().await.expect("cannot close the connection");
        Database::connect(&DataConfig { url, ..self.config.clone() }).await.expect("cannot connect")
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
        // The user of the server may not be allowed to.
        if self.is_bound.load(Ordering::Relaxed) {
            self.admin(&format!("DROP ROLE IF EXISTS {}_bound", self.name)).await;
        }
    }
}
