//! An order that counts once, however often the client sends it, by its `Idempotency-Key`.
//!
//! Needs: ironwire-web, ironwire-data, ironwire-idempotency (feature `security`), ironwire-security, async-trait,
//! sea-orm-migration, serde, tokio; for the tests ironwire-test, serde_json, and the features `testing`.
//! Settings: DATABASE_URL, and those of `tokens.rs`.

use ironwire_data::sea_orm::{ConnectionTrait, DbBackend, Statement};
use ironwire_data::{DataConfig, DataError, Database};
use ironwire_idempotency::{Idempotency, IdempotencyTable, Once, Turn};
use ironwire_security::{Auth, JwtConfig, JwtVerifier};
use ironwire_web::{App, AppError, BoxError, Config, Json, Response, Router, Server, StatusCode, post};
use sea_orm_migration::prelude::*;
use serde::{Deserialize, Serialize};

struct Orders;

impl MigrationName for Orders {
    fn name(&self) -> &str {
        "0001_orders"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Orders {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "CREATE TABLE orders (id bigserial PRIMARY KEY, item text NOT NULL)";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }
}

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(IdempotencyTable), Box::new(Orders)]
    }
}

#[derive(Deserialize)]
struct Order {
    item: String,
}

#[derive(Serialize)]
struct Ordered {
    id: i64,
}

/// `Once` comes before the argument that reads the body.
async fn order(once: Once, Json(order): Json<Order>) -> Result<Response, AppError> {
    let work = match once.begin().await? {
        Turn::First(work) => work,
        // It was done before: the same answer again.
        Turn::Again(answer) => return Ok(answer),
    };
    // Everything through `work.db()`: `commit` keeps it together with the answer, and an error undoes it.
    // Another service gets `work.key()`, or an event with `publish(work.db(), ...)`.
    let sql = "INSERT INTO orders (item) VALUES ($1) RETURNING id";
    let insert = Statement::from_sql_and_values(DbBackend::Postgres, sql, [order.item.into()]);
    let row = work.db().query_one_raw(insert).await.map_err(DataError::from)?;
    let row = row.ok_or_else(|| AppError::internal("INSERT gave no id"))?;
    let id = row.try_get("", "id").map_err(DataError::from)?;
    work.commit((StatusCode::CREATED, Json(Ordered { id }))).await
}

fn app(db: &Database, auth: &Auth) -> App {
    // Each user has keys of their own. An answer is kept for a day.
    Router::new().route("/orders", post(order)).with_state(Idempotency::for_users(db, auth))
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    let db = Database::connect(&DataConfig::from_env()?).await?;
    db.migrate::<Migrator>().await?;
    let auth = Auth::new().with_jwt(JwtVerifier::new(JwtConfig::from_env()?)?);
    Server::new(app(&db, &auth), Config::from_env()?).run().await?;
    db.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_data::testing::TestDatabase;
    use ironwire_security::testing::TestIssuer;
    use ironwire_test::TestClient;
    use serde_json::json;

    #[tokio::test]
    #[ignore = "needs TEST_DATABASE_URL"]
    async fn it_counts_once() {
        let test = TestDatabase::create().await;
        let db = test.connect().await;
        db.migrate::<Migrator>().await.unwrap();
        let issuer = TestIssuer::start().await;
        let client = TestClient::new(app(&db, &issuer.auth()));
        let ada = issuer.bearer("ada", &[]);
        let order = |key: &str, item: &str| {
            let request = client.post("/orders").header("Authorization", &ada).header("Idempotency-Key", key);
            request.json(&json!({ "item": item })).send()
        };
        let first = order("5f0c", "tea").await;
        assert_eq!((first.status().as_u16(), first.text()), (201, r#"{"id":1}"#));
        let again = order("5f0c", "tea").await;
        assert_eq!((again.status().as_u16(), again.text()), (201, r#"{"id":1}"#));
        assert_eq!(again.header("idempotency-replayed"), "true");
        assert_eq!(order("5f0c", "milk").await.status(), 422, "the key was for something else");
        assert_eq!(order("77aa", "tea").await.text(), r#"{"id":2}"#);
        test.remove().await;
    }
}
