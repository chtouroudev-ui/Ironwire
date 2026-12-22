//! The service `stock`.

use crate::{InStock, OrderPlaced, is_sku};
use ironwire_data::{DataError, Database};
use ironwire_messaging::{Event, EventTables, Handler};
use ironwire_telemetry::HttpLayer;
use ironwire_web::{App, AppError, Invalid, Json, Path, Router, State, Valid, Validate, get};
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, ExprTrait, QueryFilter};
use sea_orm_migration::prelude::{
    ConnectionTrait, DbErr, MigrationName, MigrationTrait, MigratorTrait, SchemaManager, async_trait,
};
use serde::Deserialize;

/// How many there are of each thing.
pub mod level {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "stock")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub sku: String,
        pub quantity: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// What was taken away, and for which order.
pub mod taken {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "taken")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        /// Not unique: that an event has its effect once is the work of the inbox.
        pub order_id: i64,
        pub sku: String,
        pub quantity: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(EventTables), Box::new(CreateStock)]
    }
}

struct CreateStock;

impl MigrationName for CreateStock {
    fn name(&self) -> &str {
        "0001_create_stock"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for CreateStock {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "CREATE TABLE stock (sku text PRIMARY KEY, quantity integer NOT NULL);
        CREATE TABLE taken (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            order_id bigint NOT NULL,
            sku text NOT NULL,
            quantity integer NOT NULL
        )";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared("DROP TABLE taken; DROP TABLE stock").await?;
        Ok(())
    }
}

pub fn app(db: Database) -> App {
    Router::new()
        .route("/stock/:sku", get(show).put(set))
        .ready_check(|db: Database| async move { db.ping().await })
        .layer(HttpLayer::new())
        .with_state(db)
}

async fn show(State(db): State<Database>, Path(sku): Path<String>) -> Result<Json<InStock>, AppError> {
    let row = level::Entity::find_by_id(sku).one(db.orm()).await.map_err(DataError::from)?;
    let row = row.ok_or_else(AppError::not_found)?;
    Ok(Json(InStock { sku: row.sku, quantity: row.quantity }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StockBody {
    quantity: i32,
}

impl Validate for StockBody {
    fn validate(&self, invalid: &mut Invalid) {
        invalid.check((0..=1_000_000).contains(&self.quantity), "quantity", "must be from 0 to 1000000");
    }
}

async fn set(
    State(db): State<Database>,
    Path(sku): Path<String>,
    Valid(Json(body)): Valid<Json<StockBody>>,
) -> Result<Json<InStock>, AppError> {
    if !is_sku(&sku) {
        return Err(AppError::not_found());
    }
    let row = level::ActiveModel { sku: Set(sku.clone()), quantity: Set(body.quantity) };
    let or_replace = OnConflict::column(level::Column::Sku).update_column(level::Column::Quantity).to_owned();
    level::Entity::insert(row).on_conflict(or_replace).exec(db.orm()).await.map_err(DataError::from)?;
    Ok(Json(InStock { sku, quantity: body.quantity }))
}

/// Takes what was ordered out of the stock.
pub struct TakeOut;

impl Handler for TakeOut {
    async fn handle(&self, event: &Event, db: &DatabaseTransaction) -> Result<(), AppError> {
        let OrderPlaced { order, sku, quantity } = event.json()?;
        let less = Expr::col(level::Column::Quantity).sub(quantity);
        let update = level::Entity::update_many().col_expr(level::Column::Quantity, less);
        let changed = update.filter(level::Column::Sku.eq(&sku)).exec(db).await?;
        if changed.rows_affected == 0 {
            return Err(AppError::internal("this was never in stock"));
        }
        let row = taken::ActiveModel { id: NotSet, order_id: Set(order), sku: Set(sku), quantity: Set(quantity) };
        row.insert(db).await?;
        Ok(())
    }
}
