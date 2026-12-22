//! The table.

use ironwire_data::sea_orm_migration::prelude::*;

/// Creates the table `jobs`. Add it to `Migrator::migrations`: `Box::new(JobTables)`.
pub struct JobTables;

impl MigrationName for JobTables {
    fn name(&self) -> &str {
        "ironwire_jobs_0001"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for JobTables {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "CREATE TABLE jobs (
            name text PRIMARY KEY,
            -- For which time it ran last, in microseconds since 1970.
            due bigint NOT NULL,
            -- The number of that run, and how often it was begun.
            run bigint NOT NULL DEFAULT 0,
            attempt integer NOT NULL DEFAULT 0,
            started_at timestamptz,
            finished_at timestamptz,
            -- done, failed, too long, cut off or skipped.
            result text,
            -- Nobody else may run it before this. NULL if nobody runs it.
            locked_until timestamptz
        )";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared("DROP TABLE jobs").await?;
        Ok(())
    }
}
