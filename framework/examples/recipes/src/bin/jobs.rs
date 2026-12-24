//! Work at certain times, each run on one of all instances.
//!
//! Needs: ironwire-web, ironwire-data, ironwire-jobs, sea-orm-migration, async-trait, tokio,
//! tracing; for the tests ironwire-data with the feature `testing`.
//! Settings: DATABASE_URL.

use ironwire_data::sea_orm::ConnectionTrait;
use ironwire_data::{DataConfig, DataError, Database};
use ironwire_jobs::{Job, JobTables, Jobs, Schedule};
use ironwire_web::{BoxError, Config, Router, Server};
use sea_orm_migration::prelude::*;
use std::time::Duration;

struct Reports;

impl MigrationName for Reports {
    fn name(&self) -> &str {
        "0001_reports"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Reports {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared("CREATE TABLE reports (made_at timestamptz NOT NULL)").await?;
        Ok(())
    }
}

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(JobTables), Box::new(Reports)]
    }
}

/// If an instance is killed, another one does its run again. `finish_in` in the same transaction as
/// the work makes that count once.
fn report(db: &Database, schedule: Schedule) -> Job {
    let db = db.clone();
    Job::new("report", schedule, move |run| {
        let db = db.clone();
        async move {
            let transaction = db.begin().await?;
            let insert = transaction.execute_unprepared("INSERT INTO reports VALUES (now())").await;
            insert.map_err(DataError::from)?;
            run.finish_in(&transaction).await?;
            transaction.commit().await.map_err(DataError::from)?;
            tracing::info!(due = %run.due(), "a report is written");
            Ok(())
        }
    })
    .limit(Duration::from_secs(600))
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    let db = Database::connect(&DataConfig::from_env()?).await?;
    db.migrate::<Migrator>().await?;
    let nightly = Schedule::cron("0 3 * * MON-FRI", "Europe/Paris")?;
    let jobs = Jobs::new(db.clone()).add(report(&db, nightly)).start();
    Server::new(Router::new().with_state(()), Config::from_env()?).run().await?;
    // After the server, and before the database.
    jobs.stop().await;
    db.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_data::sqlx;
    use ironwire_data::testing::TestDatabase;
    use std::time::Instant;

    #[tokio::test]
    #[ignore = "needs PostgreSQL: scripts/postgres.sh start"]
    async fn it_runs() {
        let test = TestDatabase::create().await;
        let db = test.connect().await;
        db.migrate::<Migrator>().await.unwrap();
        let jobs = Jobs::new(db.clone()).add(report(&db, Schedule::every(Duration::from_secs(1)))).start();
        let start = Instant::now();
        while sqlx::query_scalar::<_, i64>("SELECT count(*) FROM reports").fetch_one(&db).await.unwrap() == 0 {
            assert!(start.elapsed() < Duration::from_secs(30), "it does not run");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        jobs.stop().await;
        test.remove().await;
    }
}
