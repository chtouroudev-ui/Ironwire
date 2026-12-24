//! MongoDB: documents, a filter, a change that loses no other.
//!
//! Needs: ironwire-web, ironwire-mongo, serde, tokio; for the tests ironwire-test, ironwire-mongo
//! with the feature `testing`, serde_json.
//! Settings: MONGODB_URL, with a database.

use ironwire_mongo::{Entity, Filter, Mongo, MongoConfig, ObjectId, Page, Repository};
use ironwire_web::{App, AppError, BoxError, Config, Json, Path, Query, Router, Server, State, StatusCode, get, post};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Item {
    #[serde(rename = "_id")]
    id: ObjectId,
    name: String,
    stock: i64,
    /// Goes up with each change: see `sell`.
    version: i64,
}

impl Entity for Item {
    const COLLECTION: &'static str = "items";
    type Id = ObjectId;
}

const ITEMS: Repository<Item> = Repository::new();

#[derive(Deserialize)]
struct NewItem {
    name: String,
    stock: i64,
}

async fn add(State(db): State<Mongo>, Json(new): Json<NewItem>) -> Result<(StatusCode, String), AppError> {
    let item = Item { id: ObjectId::new(), name: new.name, stock: new.stock, version: 0 };
    ITEMS.insert(&db, &item).await?;
    Ok((StatusCode::CREATED, item.id.to_hex()))
}

#[derive(Deserialize)]
struct Search {
    name: String,
}

/// What a client sends is only ever a value in a `Filter`.
async fn find(State(db): State<Mongo>, Query(search): Query<Search>) -> Result<Json<Vec<String>>, AppError> {
    let filter = Filter::new().eq("name", search.name).gt("stock", 0);
    let items = ITEMS.find(&db, filter, Page::of(20).sort_by("_id")).await?;
    Ok(Json(items.into_iter().map(|it| it.id.to_hex()).collect()))
}

/// Of two that sell at once, one gets a 409 and nothing is lost.
async fn sell(State(db): State<Mongo>, Path(id): Path<String>) -> Result<StatusCode, AppError> {
    let id = ObjectId::parse_str(&id).map_err(|_| AppError::not_found())?;
    let mut item = ITEMS.find_by_id(&db, id).await?.ok_or_else(AppError::not_found)?;
    if item.stock == 0 {
        return Err(AppError::conflict("There are none left."));
    }
    let seen = Filter::new().eq("version", item.version);
    item.stock -= 1;
    item.version += 1;
    if !ITEMS.replace_if(&db, &item, seen).await? {
        return Err(AppError::conflict("Somebody was faster. Try again."));
    }
    Ok(StatusCode::NO_CONTENT)
}

fn app(db: Mongo) -> App {
    Router::new()
        .route("/items", get(find).post(add))
        .route("/items/:id/sales", post(sell))
        .ready_check(|db: Mongo| async move { db.ping().await })
        .with_state(db)
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    let db = Mongo::connect(&MongoConfig::from_env()?).await?;
    ITEMS.index(&db, &["name"]).await?;
    Server::new(app(db), Config::from_env()?).run().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_mongo::testing::TestDatabase;
    use ironwire_test::TestClient;
    use serde_json::json;

    #[tokio::test]
    #[ignore = "needs MongoDB: scripts/mongo.sh start"]
    async fn an_item_is_sold_out() {
        let test = TestDatabase::create().await;
        let client = TestClient::new(app(test.connect().await));
        let added = client.post("/items").json(&json!({ "name": "Cup", "stock": 1 })).send().await;
        assert_eq!(added.status(), 201);
        let found = async || client.get("/items?name=Cup").send().await.json::<Vec<String>>();
        assert_eq!(found().await, [added.text()]);
        let sales = format!("/items/{}/sales", added.text());
        assert_eq!(client.post(&sales).send().await.status(), 204);
        assert_eq!(client.post(&sales).send().await.status(), 409);
        assert!(found().await.is_empty());
        test.remove().await;
    }
}
