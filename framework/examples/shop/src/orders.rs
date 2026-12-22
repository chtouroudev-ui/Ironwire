//! The service `orders`.

use crate::{InStock, OrderPlaced, is_sku};
use ironwire_client::{Caller, Client};
use ironwire_data::{DataError, Database, Repository};
use ironwire_messaging::{EventTables, publish};
use ironwire_telemetry::HttpLayer;
use ironwire_web::{
    App, AppError, FromRef, Invalid, IntoResponse, Json, Path, Router, State, StatusCode, Valid, Validate, get, post,
};
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm_migration::prelude::*;
use serde::Deserialize;

pub mod order {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, serde::Serialize)]
    #[sea_orm(table_name = "orders")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub sku: String,
        pub quantity: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

const ORDERS: Repository<order::Model, i64> = Repository::new();

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(EventTables), Box::new(CreateOrders)]
    }
}

struct CreateOrders;

impl MigrationName for CreateOrders {
    fn name(&self) -> &str {
        "0001_create_orders"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for CreateOrders {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "CREATE TABLE orders (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            sku text NOT NULL,
            quantity integer NOT NULL CHECK (quantity > 0)
        )";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared("DROP TABLE orders").await?;
        Ok(())
    }
}

#[derive(Clone)]
struct Shop {
    db: Database,
    stock: Client,
}

impl FromRef<Shop> for Database {
    fn from_ref(shop: &Shop) -> Database {
        shop.db.clone()
    }
}

impl FromRef<Shop> for Client {
    fn from_ref(shop: &Shop) -> Client {
        shop.stock.clone()
    }
}

/// `stock` is a client whose base URL is that service.
pub fn app(db: Database, stock: Client) -> App {
    Router::new()
        .route("/orders", post(create))
        .route("/orders/:id", get(show))
        .ready_check(|shop: Shop| async move { shop.db.ping().await })
        .layer(HttpLayer::new())
        .with_state(Shop { db, stock })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrderBody {
    sku: String,
    quantity: i32,
}

impl Validate for OrderBody {
    fn validate(&self, invalid: &mut Invalid) {
        invalid.check(is_sku(&self.sku), "sku", "must have 1 to 40 letters, digits, - or _");
        invalid.check((1..=1000).contains(&self.quantity), "quantity", "must be from 1 to 1000");
    }
}

async fn create(
    State(db): State<Database>,
    State(stock): State<Client>,
    caller: Caller,
    Valid(Json(body)): Valid<Json<OrderBody>>,
) -> Result<impl IntoResponse, AppError> {
    let answer = stock.get(&format!("/stock/{}", body.sku)).caller(&caller).send().await?;
    if answer.status() == StatusCode::NOT_FOUND {
        return Err(AppError::conflict("There is no such thing."));
    }
    let there: InStock = answer.json()?;
    if there.quantity < body.quantity {
        return Err(AppError::conflict("There are not enough of this."));
    }

    // The order and its event, or neither.
    let transaction = db.begin().await?;
    let order = order::ActiveModel { id: NotSet, sku: Set(body.sku), quantity: Set(body.quantity) };
    let order = ORDERS.save(&transaction, order).await?;
    let event = OrderPlaced { order: order.id, sku: order.sku.clone(), quantity: order.quantity };
    publish(&transaction, "orders.placed", &event).await?;
    transaction.commit().await.map_err(DataError::from)?;
    Ok((StatusCode::CREATED, [("location", format!("/orders/{}", order.id))], Json(order)))
}

async fn show(State(db): State<Database>, Path(id): Path<i64>) -> Result<Json<order::Model>, AppError> {
    ORDERS.find_by_id(db.orm(), id).await?.map(Json).ok_or_else(AppError::not_found)
}
