//! Work of several steps in several services, with an undo for each: an order that takes something out of the
//! stock and then a payment. If there is no money, what was taken goes back, also if a process is killed.
//!
//! Needs: ironwire-web, ironwire-data, ironwire-messaging, ironwire-saga, ironwire-security, sea-orm-migration,
//! async-trait, serde, tokio; for the tests ironwire-test, serde_json, and the feature `testing` of ironwire-data,
//! ironwire-messaging and ironwire-security.
//! Settings: DATABASE_URL, NATS_URL, as in `events.rs`, which also says how to run NATS; JWT_ISSUER, JWT_AUDIENCE,
//! JWT_JWKS_URL, as in `tokens.rs`, for those who repair.

use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, Statement, Value};
use ironwire_data::{DataConfig, DataError, Database, sqlx};
use ironwire_messaging::{EventTables, Messaging, MessagingConfig};
use ironwire_saga::{Call, End, Ended, Part, Saga, SagaTables, start_part, undone_by_hand};
use ironwire_web::{App, AppError, BoxError, Config, FromRef, Json, Path, Router, Server, State, StatusCode, get, post};
use ironwire_security::{Auth, JwtConfig, JwtVerifier};
use sea_orm_migration::prelude::*;
use serde::{Deserialize, Serialize};

struct Tables;

impl MigrationName for Tables {
    fn name(&self) -> &str {
        "0001_orders_stock_and_accounts"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Tables {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "CREATE TABLE orders (saga text PRIMARY KEY, state text NOT NULL);
            CREATE TABLE stock (item text PRIMARY KEY, pieces bigint NOT NULL, cents bigint NOT NULL);
            CREATE TABLE accounts (name text PRIMARY KEY, cents bigint NOT NULL);
            INSERT INTO stock VALUES ('tea', 10, 400);
            INSERT INTO accounts VALUES ('ada', 1000)";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }
}

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        // Both of the first are for each service that begins a saga or does a step of one.
        vec![Box::new(EventTables), Box::new(SagaTables), Box::new(Tables)]
    }
}

/// How many rows this has changed.
async fn change(db: &DatabaseTransaction, sql: &str, values: impl IntoIterator<Item = Value>) -> Result<u64, AppError> {
    let statement = Statement::from_sql_and_values(DbBackend::Postgres, sql, values);
    Ok(db.execute_raw(statement).await.map_err(DataError::from)?.rows_affected())
}

/// What a saga knows. It is kept in its table as JSON.
#[derive(Serialize, Deserialize)]
struct Order {
    who: String,
    item: String,
    /// From the answer of the stock.
    #[serde(default)]
    cents: i64,
}

#[derive(Serialize, Deserialize)]
struct TakeOut {
    item: String,
}

#[derive(Serialize, Deserialize)]
struct Pay {
    who: String,
    cents: i64,
}

/// Usually in another service, with a database of its own.
struct Stock;

impl Part for Stock {
    type Ask = TakeOut;
    /// What it costs.
    type Answer = i64;

    /// All changes go through `db`: only they count once. A 4xx says no, and the steps before are undone; after
    /// any other error this is tried again.
    async fn act(&self, ask: &TakeOut, _: &Call, db: &DatabaseTransaction) -> Result<i64, AppError> {
        let sql = "UPDATE stock SET pieces = pieces - 1 WHERE item = $1 AND pieces > 0 RETURNING cents";
        let update = Statement::from_sql_and_values(DbBackend::Postgres, sql, [ask.item.clone().into()]);
        let row = db.query_one_raw(update).await.map_err(DataError::from)?;
        let row = row.ok_or_else(|| AppError::conflict("there is none left"))?;
        Ok(row.try_get("", "cents").map_err(DataError::from)?)
    }

    /// Adds back what it took. It does not write an old number over it: others have changed it since.
    async fn undo(&self, ask: &TakeOut, _: &i64, _: &Call, db: &DatabaseTransaction) -> Result<(), AppError> {
        change(db, "UPDATE stock SET pieces = pieces + 1 WHERE item = $1", [ask.item.clone().into()]).await?;
        Ok(())
    }
}

struct Payment;

impl Part for Payment {
    type Ask = Pay;
    type Answer = ();

    /// A payment service on the internet would get `call.key()` as its `Idempotency-Key`: the same step can be
    /// tried more than once. In `undo` it is another key.
    async fn act(&self, ask: &Pay, _: &Call, db: &DatabaseTransaction) -> Result<(), AppError> {
        let sql = "UPDATE accounts SET cents = cents - $2 WHERE name = $1 AND cents >= $2";
        match change(db, sql, [ask.who.clone().into(), ask.cents.into()]).await? {
            0 => Err(AppError::conflict("not enough money")),
            _ => Ok(()),
        }
    }

    async fn undo(&self, ask: &Pay, _: &(), _: &Call, db: &DatabaseTransaction) -> Result<(), AppError> {
        let sql = "UPDATE accounts SET cents = cents + $2 WHERE name = $1";
        change(db, sql, [ask.who.clone().into(), ask.cents.into()]).await?;
        Ok(())
    }
}

struct Tell;

impl Ended<Order> for Tell {
    async fn ended(&self, id: &str, _: &Order, end: &End, db: &DatabaseTransaction) -> Result<(), AppError> {
        let state = match end {
            End::Done => "done".to_string(),
            End::Undone(reason) => format!("not done: {reason}"),
        };
        change(db, "UPDATE orders SET state = $2 WHERE saga = $1", [id.into(), state.into()]).await?;
        Ok(())
    }
}

/// The names of its steps are those of `start_part`. To change the steps later, give it another name.
fn buy() -> Saga<Order> {
    Saga::new("buy")
        .step("stock", |it: &Order| TakeOut { item: it.item.clone() }, |it, cents: i64| it.cents = cents)
        .step("payment", |it| Pay { who: it.who.clone(), cents: it.cents }, |_, ()| ())
        .on_end(Tell)
}

#[derive(Clone)]
struct Shop {
    db: Database,
    buy: Saga<Order>,
}

impl FromRef<Shop> for Database {
    fn from_ref(shop: &Shop) -> Database {
        shop.db.clone()
    }
}

/// The order and its saga are in one transaction. The answer comes before the work is done.
async fn order(State(shop): State<Shop>, Json(order): Json<Order>) -> Result<(StatusCode, String), AppError> {
    let transaction = shop.db.begin().await?;
    let id = shop.buy.start(&transaction, &order).await?;
    change(&transaction, "INSERT INTO orders VALUES ($1, 'pending')", [id.clone().into()]).await?;
    transaction.commit().await.map_err(DataError::from)?;
    Ok((StatusCode::ACCEPTED, id))
}

async fn state(State(db): State<Database>, Path(id): Path<String>) -> Result<String, AppError> {
    let state = sqlx::query_scalar::<_, String>("SELECT state FROM orders WHERE saga = $1").bind(id);
    state.fetch_optional(&db).await.map_err(DataError::from)?.ok_or_else(AppError::not_found)
}

/// The sagas whose undo goes on failing: which part, which step, and why. There is an alert for them.
async fn stuck(State(shop): State<Shop>) -> Result<String, AppError> {
    let all = shop.buy.stuck(&shop.db).await?;
    Ok(all.iter().map(|it| format!("{} {} {}: {}\n", it.id, it.part, it.step, it.reason)).collect())
}

/// Lets it go on, once the part is repaired or the undo is done by hand.
async fn again(State(shop): State<Shop>, Path(id): Path<String>) -> Result<(), AppError> {
    let transaction = shop.db.begin().await?;
    shop.buy.again(&transaction, &id).await?;
    transaction.commit().await.map_err(DataError::from)?;
    Ok(())
}

/// In the service of the stock: a person puts the piece back, and the part is told so in the same transaction. Or the
/// part would do it a second time, once it works again. Then call `again`.
async fn put_back(State(db): State<Database>, Path((id, item)): Path<(String, String)>) -> Result<(), AppError> {
    let transaction = db.begin().await?;
    // A 409 if there is nothing to undo.
    undone_by_hand(&transaction, "stock", &id, 0).await?;
    if change(&transaction, "UPDATE stock SET pieces = pieces + 1 WHERE item = $1", [item.into()]).await? == 0 {
        return Err(AppError::not_found());
    }
    transaction.commit().await.map_err(DataError::from)?;
    Ok(())
}

fn app(shop: Shop, auth: &Auth) -> App {
    // The crate does not ask who somebody is.
    let repair = Router::new()
        .route("/", get(stuck))
        .route("/:id/again", post(again))
        .route("/:id/stock/:item", post(put_back))
        .route_layer(auth.require_role("OPERATOR"));
    Router::new()
        .route("/orders", post(order))
        // Here whoever knows the ID may see it. For orders of users see `tokens.rs`.
        .route("/orders/:id", get(state))
        .nest("/repair", repair)
        .with_state(shop)
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    let auth = Auth::new().with_jwt(JwtVerifier::new(JwtConfig::from_env()?)?);
    let db = Database::connect(&DataConfig::from_env()?).await?;
    db.migrate::<Migrator>().await?;
    let messaging = Messaging::connect(&MessagingConfig::from_env()?).await?;
    // The questions and answers of a saga are events: each service needs its relay.
    let relay = messaging.start_relay(db.clone());
    let buy = buy();
    let sagas = buy.run(&messaging, db.clone());
    let stock = start_part(&messaging, "stock", db.clone(), Stock);
    let payment = start_part(&messaging, "payment", db.clone(), Payment);
    Server::new(app(Shop { db: db.clone(), buy }, &auth), Config::from_env()?).run().await?;
    // After the server, and before the database.
    for it in [stock, payment, sagas] {
        it.stop().await;
    }
    relay.stop().await;
    db.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_data::testing::TestDatabase;
    use ironwire_messaging::testing::TestNats;
    use ironwire_security::testing::TestIssuer;
    use ironwire_test::TestClient;
    use serde_json::json;
    use std::time::{Duration, Instant};

    #[tokio::test]
    #[ignore = "needs PostgreSQL and NATS: scripts/postgres.sh start, scripts/nats-server.sh"]
    async fn what_is_not_paid_goes_back() {
        let test = TestDatabase::create().await;
        let db = test.connect().await;
        db.migrate::<Migrator>().await.unwrap();
        let mut nats = TestNats::new();
        nats.start().await;
        let config = MessagingConfig::from_variables(|name| (name == "NATS_URL").then(|| nats.url.clone()));
        let messaging = Messaging::connect(&config.unwrap()).await.unwrap();
        let relay = messaging.start_relay(db.clone());
        let buy = buy();
        let running = [
            buy.run(&messaging, db.clone()),
            start_part(&messaging, "stock", db.clone(), Stock),
            start_part(&messaging, "payment", db.clone(), Payment),
        ];
        let issuer = TestIssuer::start().await;
        let client = TestClient::new(app(Shop { db: db.clone(), buy }, &issuer.auth()));
        // 1000 cents are enough for two.
        for expected in ["done", "done", "not done: not enough money"] {
            let answer = client.post("/orders").json(&json!({ "who": "ada", "item": "tea" })).send().await;
            assert_eq!(answer.status(), 202);
            let (path, start) = (format!("/orders/{}", answer.text()), Instant::now());
            let state = loop {
                let state = client.get(&path).send().await.text().to_string();
                if state != "pending" {
                    break state;
                }
                assert!(start.elapsed() < Duration::from_secs(60), "the saga does not end");
                tokio::time::sleep(Duration::from_millis(50)).await;
            };
            assert_eq!(state, expected);
        }
        let left = "SELECT (SELECT pieces FROM stock), (SELECT cents FROM accounts)";
        assert_eq!(sqlx::query_as::<_, (i64, i64)>(left).fetch_one(db.pool()).await.unwrap(), (8, 200));
        // Nothing is stuck, and only an operator can ask.
        for (roles, status) in [(&[][..], 403), (&["OPERATOR"], 200)] {
            let answer = client.get("/repair").header("Authorization", &issuer.bearer("eve", roles)).send().await;
            assert_eq!((answer.status().as_u16(), answer.text() == ""), (status, status == 200));
        }
        assert_eq!(client.get("/repair").send().await.status(), 401);
        let operator = issuer.bearer("eve", &["OPERATOR"]);
        let answer = client.post("/repair/none/stock/tea").header("Authorization", &operator).send().await;
        assert_eq!(answer.status(), 409);
        for it in running {
            it.stop().await;
        }
        relay.stop().await;
        test.remove().await;
    }
}
