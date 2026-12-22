//! The service of `bench/crud/SPEC.md`: one table, plain SQL through SQLx, no
//! ORM. It only uses what `ironwire-web` and `ironwire-data` offer to every
//! application. For how to write one, see `examples/crud` instead.

use ironwire_data::{DataError, Database};
use ironwire_web::{
    App, AppError, Invalid, Json, Path, Query, Router, State, StatusCode, Valid, Validate, get,
};
use serde::{Deserialize, Serialize};

const MOST_ID: i64 = 999_999_999_999_999;

#[derive(Serialize, sqlx::FromRow)]
struct Item {
    id: i64,
    name: String,
    description: String,
    price_cents: i32,
    quantity: i32,
}

#[derive(Deserialize)]
struct ItemBody {
    name: String,
    description: String,
    price_cents: i32,
    quantity: i32,
}

impl Validate for ItemBody {
    fn validate(&self, invalid: &mut Invalid) {
        let text = |text: &str, least: usize, most: usize| {
            (least..=most).contains(&text.chars().count()) && !text.contains('\0')
        };
        invalid.check(text(&self.name, 1, 200), "name", "is not valid");
        invalid.check(text(&self.description, 0, 2000), "description", "is not valid");
        invalid.check(self.price_cents >= 0, "price_cents", "is not valid");
        invalid.check(self.quantity >= 0, "quantity", "is not valid");
    }
}

#[derive(Deserialize)]
#[serde(transparent)]
struct Id(i64);

impl Validate for Id {
    fn validate(&self, invalid: &mut Invalid) {
        invalid.check((1..=MOST_ID).contains(&self.0), "id", "is not valid");
    }
}

fn default_limit() -> i64 {
    20
}

#[derive(Deserialize)]
struct Page {
    #[serde(default = "default_limit")]
    limit: i64,
    #[serde(default)]
    after: i64,
}

impl Validate for Page {
    fn validate(&self, invalid: &mut Invalid) {
        invalid.check((1..=100).contains(&self.limit), "limit", "is not valid");
        invalid.check((0..=MOST_ID).contains(&self.after), "after", "is not valid");
    }
}

/// The body of an error, as the specification has it.
#[derive(Serialize)]
struct Problem {
    error: &'static str,
}

fn problem(error: &AppError) -> (StatusCode, Json<Problem>) {
    let (status, error) = match error.status() {
        // The specification has no other status for a request that is wrong.
        StatusCode::UNPROCESSABLE_ENTITY | StatusCode::UNSUPPORTED_MEDIA_TYPE | StatusCode::BAD_REQUEST => {
            (StatusCode::BAD_REQUEST, "bad request")
        }
        StatusCode::NOT_FOUND => (StatusCode::NOT_FOUND, "not found"),
        other => (other, other.canonical_reason().unwrap_or("error")),
    };
    (status, Json(Problem { error }))
}

async fn show(State(db): State<Database>, Valid(Path(Id(id))): Valid<Path<Id>>) -> Result<Json<Item>, AppError> {
    let sql = "SELECT id, name, description, price_cents, quantity FROM items WHERE id = $1";
    let item = sqlx::query_as(sql).bind(id).fetch_optional(db.pool()).await.map_err(DataError::from)?;
    item.map(Json).ok_or_else(AppError::not_found)
}

async fn list(
    State(db): State<Database>,
    Valid(Query(page)): Valid<Query<Page>>,
) -> Result<Json<Vec<Item>>, AppError> {
    let sql = "SELECT id, name, description, price_cents, quantity FROM items WHERE id > $1 ORDER BY id LIMIT $2";
    let items = sqlx::query_as(sql).bind(page.after).bind(page.limit).fetch_all(db.pool()).await;
    Ok(Json(items.map_err(DataError::from)?))
}

async fn create(
    State(db): State<Database>,
    Valid(Json(body)): Valid<Json<ItemBody>>,
) -> Result<(StatusCode, Json<Item>), AppError> {
    let sql = "INSERT INTO items (name, description, price_cents, quantity) VALUES ($1, $2, $3, $4) \
               RETURNING id, name, description, price_cents, quantity";
    let query = sqlx::query_as(sql).bind(body.name).bind(body.description).bind(body.price_cents).bind(body.quantity);
    let item = query.fetch_one(db.pool()).await.map_err(DataError::from)?;
    Ok((StatusCode::CREATED, Json(item)))
}

async fn replace(
    State(db): State<Database>,
    Valid(Path(Id(id))): Valid<Path<Id>>,
    Valid(Json(body)): Valid<Json<ItemBody>>,
) -> Result<Json<Item>, AppError> {
    let sql = "UPDATE items SET name = $2, description = $3, price_cents = $4, quantity = $5 WHERE id = $1 \
               RETURNING id, name, description, price_cents, quantity";
    let query = sqlx::query_as(sql).bind(id).bind(body.name).bind(body.description);
    let query = query.bind(body.price_cents).bind(body.quantity);
    let item = query.fetch_optional(db.pool()).await.map_err(DataError::from)?;
    item.map(Json).ok_or_else(AppError::not_found)
}

async fn delete(State(db): State<Database>, Valid(Path(Id(id))): Valid<Path<Id>>) -> Result<StatusCode, AppError> {
    let query = sqlx::query("DELETE FROM items WHERE id = $1").bind(id);
    let done = query.execute(db.pool()).await.map_err(DataError::from)?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    Ok(StatusCode::NO_CONTENT)
}

pub fn app(db: Database) -> App {
    Router::new()
        .route("/items", get(list).post(create))
        .route("/items/:id", get(show).put(replace).delete(delete))
        .on_error(problem)
        .with_state(db)
}
