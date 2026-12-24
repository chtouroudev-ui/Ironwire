//! Long work in small parts, which goes on where it stopped: an import of a file.
//!
//! Needs: ironwire-web, ironwire-data, ironwire-batch, sea-orm-migration, async-trait, tokio; for
//! the tests ironwire-data with the feature `testing`.
//! Settings: DATABASE_URL. Run it with the name of a file and of this import, such as its day.

use ironwire_batch::{Batch, BatchTables, Lines, Part, Step};
use ironwire_data::sea_orm::{ConnectionTrait, DbBackend, Statement};
use ironwire_data::{DataConfig, DataError, Database};
use ironwire_web::{AppError, BoxError};
use sea_orm_migration::prelude::*;
use std::path::Path;

struct Customers;

impl MigrationName for Customers {
    fn name(&self) -> &str {
        "0001_customers"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Customers {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "CREATE TABLE customers (number bigint PRIMARY KEY, name text NOT NULL)";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }
}

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(BatchTables), Box::new(Customers)]
    }
}

struct Import(Lines);

impl Step for Import {
    /// Where the next part begins: here, a byte of the file.
    type Place = u64;

    /// One part is one transaction: it counts whole or not at all.
    async fn part(&self, place: Option<u64>, part: &mut Part) -> Result<Option<u64>, AppError> {
        let (lines, next) = self.0.read(place.unwrap_or(0), 500).await?;
        for line in lines {
            // One that fails is left out, and its reason is kept.
            part.item(&format!("byte {}", line.start), async |db| {
                let (number, name) = line.text()?.split_once(';').ok_or_else(|| AppError::bad_request("no semicolon"))?;
                let number: i64 = number.parse().map_err(|_| AppError::bad_request("no number"))?;
                let insert = "INSERT INTO customers VALUES ($1, $2)";
                let insert = Statement::from_sql_and_values(DbBackend::Postgres, insert, [number.into(), name.into()]);
                db.execute_raw(insert).await.map_err(DataError::from)?;
                Ok(())
            })
            .await?;
        }
        Ok(next)
    }
}

fn import(file: &Path) -> Batch {
    // More than 100 that fail stop it.
    Batch::new("import-customers").skip_limit(100).step("read", Import(Lines::new(file)))
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    let mut arguments = std::env::args().skip(1);
    let (Some(file), Some(key)) = (arguments.next(), arguments.next()) else {
        return Err("name a file and the key of this import".into());
    };
    let db = Database::connect(&DataConfig::from_env()?).await?;
    db.migrate::<Migrator>().await?;
    let batch = import(file.as_ref());
    // With the same key again, it goes on where it stopped, or does nothing if it was done.
    let end = batch.run(&db, &key).await?;
    let skipped = batch.skipped(&db, &key, 100).await?;
    println!("{end:?}, left out: {skipped:?}");
    db.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_batch::End;
    use ironwire_data::sqlx;
    use ironwire_data::testing::TestDatabase;

    #[tokio::test]
    #[ignore = "needs PostgreSQL: scripts/postgres.sh start"]
    async fn a_file_with_a_bad_line() {
        let test = TestDatabase::create().await;
        let db = test.connect().await;
        db.migrate::<Migrator>().await.unwrap();
        let file = std::env::temp_dir().join(format!("customers-{}", std::process::id()));
        std::fs::write(&file, "1;Ada\nwhat\n2;Bob\n").unwrap();
        let batch = import(&file);
        assert_eq!(batch.run(&db, "today").await.unwrap(), End::Done);
        assert_eq!(batch.run(&db, "today").await.unwrap(), End::DoneBefore);
        let names: Vec<String> = sqlx::query_scalar("SELECT name FROM customers ORDER BY number").fetch_all(&db).await.unwrap();
        assert_eq!(names, ["Ada", "Bob"]);
        assert_eq!(batch.skipped(&db, "today", 10).await.unwrap()[0].item, "byte 6");
        std::fs::remove_file(file).unwrap();
        test.remove().await;
    }
}
