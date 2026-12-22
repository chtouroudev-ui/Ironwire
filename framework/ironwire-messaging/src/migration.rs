//! The tables.

use ironwire_data::sea_orm_migration::prelude::*;

/// Creates the tables `outbox` and `inbox`. Add it to `Migrator::migrations` of
/// a service that publishes or handles events: `Box::new(EventTables)`.
pub struct EventTables;

impl MigrationName for EventTables {
    fn name(&self) -> &str {
        "ironwire_messaging_0001"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for EventTables {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "CREATE TABLE outbox (
            position bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            id text NOT NULL,
            subject text NOT NULL,
            data bytea NOT NULL,
            traceparent text,
            tracestate text
        );
        CREATE TABLE inbox (
            consumer text NOT NULL,
            event_id text NOT NULL,
            handled_at timestamptz NOT NULL DEFAULT now(),
            PRIMARY KEY (consumer, event_id)
        );
        CREATE INDEX inbox_handled_at ON inbox (handled_at)";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared("DROP TABLE outbox; DROP TABLE inbox").await?;
        Ok(())
    }
}
