//! The table.

use ironwire_data::sea_orm_migration::prelude::*;

/// Creates the table `idempotency`. Add it to `Migrator::migrations`:
/// `Box::new(IdempotencyTable)`.
pub struct IdempotencyTable;

impl MigrationName for IdempotencyTable {
    fn name(&self) -> &str {
        "ironwire_idempotency_0001"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for IdempotencyTable {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // `id` is a hash of whose key it is, of the route and of the key, and `request` of the rest.
        let sql = "CREATE TABLE idempotency (
            id bytea PRIMARY KEY,
            -- For applications with several customers: whose row it is. Empty in all others.
            tenant text NOT NULL DEFAULT '',
            request bytea NOT NULL,
            status smallint NOT NULL,
            headers bytea NOT NULL,
            body bytea NOT NULL,
            ends_at timestamptz NOT NULL
        );
        CREATE INDEX idempotency_ends_at ON idempotency (ends_at)";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared("DROP TABLE idempotency").await?;
        Ok(())
    }
}
