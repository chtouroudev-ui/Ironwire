//! What each route does.

use crate::entity::{item, movement};
use ironwire_data::{DataError, Database, Repository};
use ironwire_web::{AppError, Invalid, Json, Path, Query, State, StatusCode, Valid, Validate};
use schemars::JsonSchema;
use sea_orm::ActiveValue::{NotSet, Set, Unchanged};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde::{Deserialize, Serialize};

const ITEMS: Repository<item::Model, i64> = Repository::new();
const MOVEMENTS: Repository<movement::Model, i64> = Repository::new();

/// An item as a client sends it. Its stock starts at 0.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemBody {
    #[schemars(length(min = 1, max = 40))]
    sku: String,
    #[schemars(length(min = 1, max = 200))]
    name: String,
    #[serde(default)]
    #[schemars(length(max = 2000))]
    description: String,
    #[schemars(range(min = 0))]
    price_cents: i32,
}

/// Checks the length in characters. PostgreSQL cannot store U+0000.
fn check_text(invalid: &mut Invalid, field: &str, text: &str, least: usize, most: usize) {
    let length = text.chars().count();
    invalid.check((least..=most).contains(&length), field, &format!("must have {least} to {most} characters"));
    invalid.check(!text.contains('\0'), field, "must not have the character U+0000");
}

impl Validate for ItemBody {
    fn validate(&self, invalid: &mut Invalid) {
        check_text(invalid, "sku", &self.sku, 1, 40);
        check_text(invalid, "name", &self.name, 1, 200);
        check_text(invalid, "description", &self.description, 0, 2000);
        invalid.check(self.price_cents >= 0, "price_cents", "must not be negative");
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MovementBody {
    /// What comes in, or what goes out if it is negative. Not 0.
    change: i32,
    #[schemars(length(min = 1, max = 200))]
    reason: String,
}

impl Validate for MovementBody {
    fn validate(&self, invalid: &mut Invalid) {
        invalid.check(self.change != 0, "change", "must not be 0");
        check_text(invalid, "reason", &self.reason, 1, 200);
    }
}

fn default_limit() -> u64 {
    20
}

#[derive(Deserialize, JsonSchema)]
pub struct Page {
    /// The last ID of the page before.
    #[serde(default)]
    after: i64,
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 100))]
    limit: u64,
}

impl Validate for Page {
    fn validate(&self, invalid: &mut Invalid) {
        invalid.check((1..=100).contains(&self.limit), "limit", "must be from 1 to 100");
    }
}

/// Says which field a 409 is about. A unique key is all that can conflict here.
fn sku_taken(error: DataError) -> AppError {
    if error.is_unique_violation() {
        return AppError::conflict("Another item has this SKU.");
    }
    error.into()
}

pub async fn list(
    State(db): State<Database>,
    Valid(Query(page)): Valid<Query<Page>>,
) -> Result<Json<Vec<item::Model>>, AppError> {
    let items = item::Entity::find().filter(item::Column::Id.gt(page.after)).order_by_asc(item::Column::Id);
    let items = items.limit(page.limit).all(db.orm()).await.map_err(DataError::from)?;
    Ok(Json(items))
}

pub async fn create(
    State(db): State<Database>,
    Valid(Json(body)): Valid<Json<ItemBody>>,
) -> Result<(StatusCode, [(&'static str, String); 1], Json<item::Model>), AppError> {
    let item = item::ActiveModel {
        id: NotSet,
        sku: Set(body.sku),
        name: Set(body.name),
        description: Set(body.description),
        price_cents: Set(body.price_cents),
        quantity: Set(0),
    };
    let item = ITEMS.save(db.orm(), item).await.map_err(sku_taken)?;
    Ok((StatusCode::CREATED, [("location", format!("/items/{}", item.id))], Json(item)))
}

pub async fn show(State(db): State<Database>, Path(id): Path<i64>) -> Result<Json<item::Model>, AppError> {
    ITEMS.find_by_id(db.orm(), id).await?.map(Json).ok_or_else(AppError::not_found)
}

pub async fn replace(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Valid(Json(body)): Valid<Json<ItemBody>>,
) -> Result<Json<item::Model>, AppError> {
    let item = item::ActiveModel {
        id: Unchanged(id),
        sku: Set(body.sku),
        name: Set(body.name),
        description: Set(body.description),
        price_cents: Set(body.price_cents),
        // Left alone: only a movement changes it.
        quantity: NotSet,
    };
    Ok(Json(ITEMS.save(db.orm(), item).await.map_err(sku_taken)?))
}

pub async fn delete(State(db): State<Database>, Path(id): Path<i64>) -> Result<StatusCode, AppError> {
    if ITEMS.delete(db.orm(), id).await? { Ok(StatusCode::NO_CONTENT) } else { Err(AppError::not_found()) }
}

pub async fn movements(
    State(db): State<Database>,
    Path(id): Path<i64>,
) -> Result<Json<Vec<movement::Model>>, AppError> {
    ITEMS.find_by_id(db.orm(), id).await?.ok_or_else(AppError::not_found)?;
    let movements = movement::Entity::find().filter(movement::Column::ItemId.eq(id));
    let movements = movements.order_by_desc(movement::Column::Id).limit(100).all(db.orm()).await;
    Ok(Json(movements.map_err(DataError::from)?))
}

#[derive(Serialize, JsonSchema)]
pub struct Moved {
    movement: movement::Model,
    quantity: i32,
}

/// Writes a movement and the new quantity of its item, or neither: each `?`
/// before the commit undoes the transaction.
pub async fn move_stock(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Valid(Json(body)): Valid<Json<MovementBody>>,
) -> Result<(StatusCode, Json<Moved>), AppError> {
    let transaction = db.begin().await?;
    // The lock makes other movements of this item wait for this one.
    let item = item::Entity::find_by_id(id).lock_exclusive().one(&transaction).await.map_err(DataError::from)?;
    let mut item = item.ok_or_else(AppError::not_found)?;
    let movement = movement::ActiveModel {
        id: NotSet,
        item_id: Set(id),
        change: Set(body.change),
        reason: Set(body.reason),
    };
    let movement = MOVEMENTS.save(&transaction, movement).await?;
    let quantity = item.quantity.checked_add(body.change).filter(|it| *it >= 0);
    item.quantity = quantity.ok_or_else(|| {
        let what = if body.change < 0 { "There are not enough of this item." } else { "There are too many of this item." };
        AppError::conflict(what)
    })?;
    let item = ITEMS.save(&transaction, item).await?;
    transaction.commit().await.map_err(DataError::from)?;
    Ok((StatusCode::CREATED, Json(Moved { movement, quantity: item.quantity })))
}
