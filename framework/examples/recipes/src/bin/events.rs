//! Events between services: none is lost, and none has its effect twice. With NATS JetStream.
//! (RabbitMQ and Kafka: the features `rabbitmq` and `kafka`; only `connect` changes.)
//!
//! Needs: ironwire-web, ironwire-data, ironwire-messaging, sea-orm-migration, async-trait, serde,
//! tokio; for the tests ironwire-test, serde_json, and the feature `testing` of ironwire-data and
//! ironwire-messaging.
//! Settings: DATABASE_URL, NATS_URL.
//! In `compose.yaml`, `NATS_URL: nats://nats:4222` for the application, and next to it:
//!   nats: { image: "nats:2.14-alpine", command: ["-js", "-sd", "/data"], volumes: ["nats:/data"] }
//! with `nats: {}` under `volumes`, and `ports: ["127.0.0.1:4222:4222"]` to reach it from this machine.
//! The tests start one of their own: the program at NATS_SERVER, or what scripts/nats-server.sh gets.

use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, Statement};
use ironwire_data::{DataConfig, DataError, Database, sqlx};
use ironwire_messaging::{Event, EventTables, Handler, Messaging, MessagingConfig, publish};
use ironwire_web::{App, AppError, BoxError, Config, Json, Path, Router, Server, State, StatusCode, get, post};
use sea_orm_migration::prelude::*;
use serde::{Deserialize, Serialize};

struct Tables;

impl MigrationName for Tables {
    fn name(&self) -> &str {
        "0001_orders_and_stock"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Tables {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "CREATE TABLE orders (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, item text NOT NULL);
            CREATE TABLE stock (item text PRIMARY KEY, pieces bigint NOT NULL);
            INSERT INTO stock VALUES ('tea', 10)";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }
}

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        // `EventTables` is for each service that publishes or handles events.
        vec![Box::new(EventTables), Box::new(Tables)]
    }
}

#[derive(Deserialize, Serialize)]
struct OrderPlaced {
    item: String,
}

/// The order and its event are in one transaction: both count, or neither.
async fn order(State(db): State<Database>, Json(order): Json<OrderPlaced>) -> Result<StatusCode, AppError> {
    let transaction = db.begin().await?;
    let insert = "INSERT INTO orders (item) VALUES ($1)";
    let insert = Statement::from_sql_and_values(DbBackend::Postgres, insert, [order.item.clone().into()]);
    transaction.execute_raw(insert).await.map_err(DataError::from)?;
    publish(&transaction, "orders.placed", &order).await?;
    transaction.commit().await.map_err(DataError::from)?;
    Ok(StatusCode::ACCEPTED)
}

async fn stock(State(db): State<Database>, Path(item): Path<String>) -> Result<String, AppError> {
    let pieces = sqlx::query_scalar::<_, i64>("SELECT pieces FROM stock WHERE item = $1").bind(item);
    pieces.fetch_optional(&db).await.map_err(DataError::from)?.map(|it| it.to_string()).ok_or_else(AppError::not_found)
}

/// Usually in another service, with a database of its own.
struct TakeOut;

impl Handler for TakeOut {
    /// All changes go through `db`: only they count once. After an error the event comes again.
    async fn handle(&self, event: &Event, db: &DatabaseTransaction) -> Result<(), AppError> {
        let OrderPlaced { item } = event.json()?;
        let update = "UPDATE stock SET pieces = pieces - 1 WHERE item = $1";
        let update = Statement::from_sql_and_values(DbBackend::Postgres, update, [item.into()]);
        db.execute_raw(update).await.map_err(DataError::from)?;
        Ok(())
    }
}

fn app(db: Database) -> App {
    Router::new().route("/orders", post(order)).route("/stock/:item", get(stock)).with_state(db)
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    let db = Database::connect(&DataConfig::from_env()?).await?;
    db.migrate::<Migrator>().await?;
    let messaging = Messaging::connect(&MessagingConfig::from_env()?).await?;
    let relay = messaging.start_relay(db.clone());
    // The name belongs to this consumer for ever: it is how NATS knows what it has had.
    let stock = messaging.start_consumer("stock", "orders.placed", db.clone(), TakeOut);
    Server::new(app(db.clone()), Config::from_env()?).run().await?;
    // After the server, and before the database.
    stock.stop().await;
    relay.stop().await;
    db.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_data::testing::TestDatabase;
    use ironwire_messaging::testing::TestNats;
    use ironwire_test::TestClient;
    use serde_json::json;
    use std::time::{Duration, Instant};

    #[tokio::test]
    #[ignore = "needs PostgreSQL and NATS: scripts/postgres.sh start, scripts/nats-server.sh"]
    async fn an_order_takes_one_out() {
        let test = TestDatabase::create().await;
        let db = test.connect().await;
        db.migrate::<Migrator>().await.unwrap();
        let mut nats = TestNats::new();
        nats.start().await;
        let config = MessagingConfig::from_variables(|name| (name == "NATS_URL").then(|| nats.url.clone()));
        let messaging = Messaging::connect(&config.unwrap()).await.unwrap();
        let relay = messaging.start_relay(db.clone());
        let consumer = messaging.start_consumer("stock", "orders.placed", db.clone(), TakeOut);
        let client = TestClient::new(app(db.clone()));
        assert_eq!(client.post("/orders").json(&json!({ "item": "tea" })).send().await.status(), 202);
        let start = Instant::now();
        while client.get("/stock/tea").send().await.text() != "9" {
            assert!(start.elapsed() < Duration::from_secs(30), "the event did not come");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        consumer.stop().await;
        relay.stop().await;
        test.remove().await;
    }
}
