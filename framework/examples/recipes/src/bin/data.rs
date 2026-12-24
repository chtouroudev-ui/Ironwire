//! PostgreSQL: a migration, SQL with values, a transaction.
//! (A table with SeaORM: `framework/starter/src/note.rs`.)
//!
//! Needs: ironwire-web, ironwire-data, sea-orm-migration, async-trait, serde, tokio; for the tests
//! ironwire-test, ironwire-data with the feature `testing`, serde_json.
//! Settings: DATABASE_URL.

use ironwire_data::{DataConfig, DataError, Database, sqlx};
use ironwire_web::{App, AppError, BoxError, Config, Json, Path, Router, Server, State, StatusCode, get, post};
use sea_orm_migration::prelude::*;
use serde::{Deserialize, Serialize};

struct Accounts;

impl MigrationName for Accounts {
    fn name(&self) -> &str {
        "0001_accounts"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Accounts {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "CREATE TABLE accounts (
            id bigint PRIMARY KEY,
            cents bigint NOT NULL CHECK (cents >= 0)
        );
        INSERT INTO accounts VALUES (1, 1000), (2, 0)";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }
}

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    /// In order. One that has run anywhere never changes again: a new one follows it.
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(Accounts)]
    }
}

#[derive(Serialize)]
struct Account {
    id: i64,
    cents: i64,
}

/// One statement: `&db`. Values go in with `bind`, never with `format!`.
async fn show(State(db): State<Database>, Path(id): Path<i64>) -> Result<Json<Account>, AppError> {
    let row = sqlx::query_as::<_, (i64, i64)>("SELECT id, cents FROM accounts WHERE id = $1").bind(id);
    // An error of the database becomes a `DataError` first, and that a 409, 503 or 500.
    let row = row.fetch_optional(&db).await.map_err(DataError::from)?;
    let (id, cents) = row.ok_or_else(AppError::not_found)?;
    Ok(Json(Account { id, cents }))
}

#[derive(Deserialize)]
struct Transfer {
    from: i64,
    to: i64,
    cents: i64,
}

/// Several statements: a transaction. If this returns early, by `?` too, all is undone.
async fn transfer(State(db): State<Database>, Json(it): Json<Transfer>) -> Result<StatusCode, AppError> {
    if it.cents <= 0 {
        return Err(AppError::bad_request("Send more than nothing."));
    }
    let mut change = db.pool().begin().await.map_err(DataError::from)?;
    let take = "UPDATE accounts SET cents = cents - $1 WHERE id = $2 AND cents >= $1";
    let taken = sqlx::query(take).bind(it.cents).bind(it.from).execute(&mut *change).await.map_err(DataError::from)?;
    if taken.rows_affected() == 0 {
        return Err(AppError::conflict("There is not enough in this account."));
    }
    let give = "UPDATE accounts SET cents = cents + $1 WHERE id = $2";
    let given = sqlx::query(give).bind(it.cents).bind(it.to).execute(&mut *change).await.map_err(DataError::from)?;
    if given.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    change.commit().await.map_err(DataError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

fn app(db: Database) -> App {
    Router::new()
        .route("/accounts/:id", get(show))
        .route("/transfers", post(transfer))
        .ready_check(|db: Database| async move { db.ping().await })
        .with_state(db)
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    let db = Database::connect(&DataConfig::from_env()?).await?;
    db.migrate::<Migrator>().await?;
    Server::new(app(db.clone()), Config::from_env()?).run().await?;
    db.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_data::testing::TestDatabase;
    use ironwire_test::TestClient;
    use serde_json::{Value, json};

    /// `TEST_DATABASE_URL` is a server on which each test makes a database of its own.
    #[tokio::test]
    #[ignore = "needs PostgreSQL: scripts/postgres.sh start"]
    async fn money_moves_whole_or_not_at_all() {
        let test = TestDatabase::create().await;
        let db = test.connect().await;
        db.migrate::<Migrator>().await.unwrap();
        let client = TestClient::new(app(db));
        let transfer = async |from, to, cents| {
            let body = json!({ "from": from, "to": to, "cents": cents });
            client.post("/transfers").json(&body).send().await.status().as_u16()
        };
        assert_eq!(transfer(1, 2, 300).await, 204);
        assert_eq!(transfer(1, 2, 701).await, 409);
        assert_eq!(transfer(1, 7, 100).await, 404);
        assert_eq!(client.get("/accounts/1").send().await.json::<Value>(), json!({ "id": 1, "cents": 700 }));
        assert_eq!(client.get("/accounts/2").send().await.json::<Value>(), json!({ "id": 2, "cents": 300 }));
        test.remove().await;
    }
}
