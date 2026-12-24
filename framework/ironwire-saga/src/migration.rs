//! The tables.

use ironwire_data::sea_orm_migration::prelude::*;

/// Creates the tables `sagas` and `saga_parts`. Add it to `Migrator::migrations` of a service that has a
/// `Saga` or a `Part`, next to `ironwire_messaging::EventTables`: `Box::new(SagaTables)`.
pub struct SagaTables;

impl MigrationName for SagaTables {
    fn name(&self) -> &str {
        "ironwire_saga_0001"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for SagaTables {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "CREATE TABLE sagas (
            id text PRIMARY KEY,
            -- For applications with several customers: whose row it is. Empty in all others.
            tenant text NOT NULL DEFAULT '',
            name text NOT NULL,
            -- The names of its steps when it began.
            steps text NOT NULL,
            data text NOT NULL,
            state text NOT NULL CHECK (state IN ('acting', 'undoing', 'stuck', 'done', 'undone')),
            -- The step that was asked last, from 0.
            step integer NOT NULL,
            tries integer NOT NULL,
            reason text,
            -- When to stop waiting for an answer.
            due_at timestamptz,
            started_at timestamptz NOT NULL DEFAULT clock_timestamp(),
            changed_at timestamptz NOT NULL DEFAULT clock_timestamp()
        );
        CREATE INDEX sagas_due_at ON sagas (due_at) WHERE due_at IS NOT NULL;
        CREATE INDEX sagas_open ON sagas (name, state) WHERE state IN ('acting', 'undoing', 'stuck');
        CREATE INDEX sagas_ended ON sagas (changed_at) WHERE state IN ('done', 'undone');
        CREATE TABLE saga_parts (
            saga text NOT NULL,
            step integer NOT NULL,
            tenant text NOT NULL DEFAULT '',
            part text NOT NULL,
            state text NOT NULL CHECK (state IN ('done', 'refused', 'undone')),
            ask text,
            answer text,
            -- When the saga was over.
            ended_at timestamptz,
            PRIMARY KEY (saga, step, part)
        );
        CREATE INDEX saga_parts_ended_at ON saga_parts (ended_at) WHERE ended_at IS NOT NULL";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared("DROP TABLE sagas; DROP TABLE saga_parts").await?;
        Ok(())
    }
}
