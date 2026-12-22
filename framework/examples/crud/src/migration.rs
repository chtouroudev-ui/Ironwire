//! The changes of the tables, in order. One that has run anywhere never
//! changes again: a new one follows it.

use sea_orm_migration::prelude::*;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(CreateItems), Box::new(CreateMovements)]
    }
}

struct CreateItems;

impl MigrationName for CreateItems {
    fn name(&self) -> &str {
        "0001_create_items"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for CreateItems {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "CREATE TABLE items (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            sku text NOT NULL UNIQUE,
            name text NOT NULL,
            description text NOT NULL,
            price_cents integer NOT NULL CHECK (price_cents >= 0),
            quantity integer NOT NULL CHECK (quantity >= 0)
        )";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared("DROP TABLE items").await?;
        Ok(())
    }
}

struct CreateMovements;

impl MigrationName for CreateMovements {
    fn name(&self) -> &str {
        "0002_create_movements"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for CreateMovements {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "CREATE TABLE movements (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            item_id bigint NOT NULL REFERENCES items ON DELETE CASCADE,
            change integer NOT NULL CHECK (change <> 0),
            reason text NOT NULL
        );
        CREATE INDEX movements_item ON movements (item_id, id)";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared("DROP TABLE movements").await?;
        Ok(())
    }
}
