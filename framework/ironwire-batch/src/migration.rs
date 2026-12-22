//! The tables.

use ironwire_data::sea_orm_migration::prelude::*;

/// Creates the tables `batches` and `batch_skips`. Add it to `Migrator::migrations`:
/// `Box::new(BatchTables)`.
pub struct BatchTables;

impl MigrationName for BatchTables {
    fn name(&self) -> &str {
        "ironwire_batch_0001"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for BatchTables {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "CREATE TABLE batches (
            name text NOT NULL,
            key text NOT NULL,
            -- running, stopped, failed or done.
            state text NOT NULL,
            -- The step it is at, and where the next part of that begins. NULL at its start.
            step text,
            place text,
            -- Another number for each run, so that one that has lost its turn cannot write.
            turn bigint NOT NULL DEFAULT 0,
            -- Nobody else may go on with it before this.
            locked_until timestamptz,
            items bigint NOT NULL DEFAULT 0,
            skipped bigint NOT NULL DEFAULT 0,
            error text,
            started_at timestamptz NOT NULL DEFAULT clock_timestamp(),
            changed_at timestamptz NOT NULL DEFAULT clock_timestamp(),
            PRIMARY KEY (name, key)
        );
        CREATE TABLE batch_skips (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            name text NOT NULL,
            key text NOT NULL,
            step text NOT NULL,
            item text NOT NULL,
            reason text NOT NULL,
            FOREIGN KEY (name, key) REFERENCES batches ON DELETE CASCADE
        );
        CREATE INDEX batch_skips_of ON batch_skips (name, key, id)";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared("DROP TABLE batch_skips, batches").await?;
        Ok(())
    }
}
