//! Several customers in one application: each sees only its own orders, and PostgreSQL itself takes care of that.
//!
//! Needs: ironwire-web, ironwire-data, ironwire-security, ironwire-tenants, ironwire-cache, async-trait, sea-orm-migration,
//! serde, tokio; for the tests ironwire-test, serde_json, and the features `testing`.
//! Settings: those of `tokens.rs`, whose tokens need a claim `org_id`, and two roles of the database: DATABASE_URL is that of
//! `shop_app`, and OWNER_DATABASE_URL that of who makes the tables. As the latter, before the first start:
//! `CREATE ROLE shop_app LOGIN PASSWORD '...'; ALTER DEFAULT PRIVILEGES GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO shop_app`.

use ironwire_cache::Cache;
use ironwire_data::sea_orm::ConnectionTrait;
use ironwire_data::{DataConfig, DataError, Database, sqlx};
use ironwire_security::{Auth, JwtConfig, JwtVerifier};
use ironwire_tenants::{TENANT_COLUMN, Tenant, TenantDatabase, Tenants, protect};
use ironwire_web::{
    App, AppError, BoxError, Config, FromRef, Json, Path, Router, Server, State, StatusCode, get, settings,
};
use sea_orm_migration::prelude::*;
use serde::{Deserialize, Serialize};
use std::time::Duration;

struct Orders;

impl MigrationName for Orders {
    fn name(&self) -> &str {
        "0001_orders"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Orders {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // The customer is a part of each key, and of each foreign key.
        let sql = format!(
            "CREATE TABLE customers (name text PRIMARY KEY);
            CREATE TABLE orders (id bigint GENERATED ALWAYS AS IDENTITY, item text NOT NULL, {TENANT_COLUMN},
                PRIMARY KEY (tenant, id))"
        );
        manager.get_connection().execute_unprepared(&sql).await?;
        protect(manager, "orders").await
    }
}

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(Orders)]
    }
}

/// What all customers may see, as far as the database goes.
const SHARED: [&str; 2] = ["public.customers", "public.seaql_migrations"];

#[derive(Clone)]
struct Shop {
    db: TenantDatabase,
    tenants: Tenants,
    /// With the customer in the key: two can have an order with the same number.
    orders: Cache<(Tenant, i64), Order>,
}

/// `Tenant` as an argument finds the `Tenants` in the state with this.
impl FromRef<Shop> for Tenants {
    fn from_ref(shop: &Shop) -> Tenants {
        shop.tenants.clone()
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Order {
    #[serde(default)]
    id: i64,
    item: String,
}

/// The column `tenant` fills itself.
async fn add(
    tenant: Tenant,
    State(shop): State<Shop>,
    Json(mut order): Json<Order>,
) -> Result<(StatusCode, Json<Order>), AppError> {
    let mut db = shop.db.begin_sqlx(&tenant).await?;
    let insert = sqlx::query_scalar("INSERT INTO orders (item) VALUES ($1) RETURNING id").bind(&order.item);
    order.id = insert.fetch_one(&mut *db).await.map_err(DataError::from)?;
    db.commit().await.map_err(DataError::from)?;
    Ok((StatusCode::CREATED, Json(order)))
}

/// The number comes from the client. If it is that of another customer, there is no such order.
async fn show(tenant: Tenant, State(shop): State<Shop>, Path(id): Path<i64>) -> Result<Json<Order>, AppError> {
    let find = async || {
        let mut db = shop.db.begin_sqlx(&tenant).await?;
        let select = sqlx::query_scalar("SELECT item FROM orders WHERE id = $1").bind(id);
        let item = select.fetch_optional(&mut *db).await.map_err(DataError::from)?.ok_or_else(AppError::not_found)?;
        Ok(Order { id, item })
    };
    Ok(Json(shop.orders.get_or_load((tenant.clone(), id), find).await?))
}

/// For a job (`jobs.rs`), which has no user: one transaction for each customer, whose names are the application's own.
async fn count(db: &TenantDatabase) -> Result<Vec<(String, i64)>, AppError> {
    let names = sqlx::query_scalar("SELECT name FROM customers ORDER BY name");
    let names: Vec<String> = names.fetch_all(db.without_tenant()).await.map_err(DataError::from)?;
    let mut counts = Vec::new();
    for name in names {
        let mut db = db.begin_sqlx(&Tenant::known(&name)?).await?;
        let count = sqlx::query_scalar("SELECT count(*) FROM orders").fetch_one(&mut *db).await;
        counts.push((name, count.map_err(DataError::from)?));
    }
    Ok(counts)
}

fn app(db: TenantDatabase, auth: &Auth) -> App {
    // The issuer sets this claim, and no user can change it.
    let tenants = Tenants::by_claim(auth, "org_id");
    let orders = Cache::new(10_000, Duration::from_secs(60));
    Router::new().route("/orders", ironwire_web::post(add)).route("/orders/:id", get(show)).with_state(Shop {
        db,
        tenants,
        orders,
    })
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    let config = DataConfig::from_env()?;
    let url: String = settings::required(&|name| std::env::var(name).ok(), "OWNER_DATABASE_URL")?;
    let owner = Database::connect(&DataConfig { url, pool_size: 1, ..config.clone() }).await?;
    owner.migrate::<Migrator>().await?;
    owner.close().await;
    // It ends here if somebody has forgotten `protect` for a table, or if the role may see everything.
    let db = TenantDatabase::new(&Database::connect(&config).await?, &SHARED).await?;
    for (name, orders) in count(&db).await? {
        tracing::info!(name, orders, "a customer");
    }
    let auth = Auth::new().with_jwt(JwtVerifier::new(JwtConfig::from_env()?)?);
    Ok(Server::new(app(db, &auth), Config::from_env()?).run().await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_data::testing::TestDatabase;
    use ironwire_security::testing::TestIssuer;
    use ironwire_test::TestClient;
    use serde_json::json;

    #[tokio::test]
    #[ignore = "needs PostgreSQL: scripts/postgres.sh start"]
    async fn two_customers() {
        let (test, issuer) = (TestDatabase::create().await, TestIssuer::start().await);
        let owner = test.connect().await;
        owner.migrate::<Migrator>().await.unwrap();
        sqlx::query("INSERT INTO customers VALUES ('acme'), ('bolt')").execute(&owner).await.unwrap();
        // The user of the tests may see everything, and `TenantDatabase` refuses it.
        assert!(TenantDatabase::new(&owner, &SHARED).await.is_err());
        let db = TenantDatabase::new(&test.connect_bound().await, &SHARED).await.unwrap();
        let client = TestClient::new(app(db.clone(), &issuer.auth()));
        let of = |org: &str| format!("Bearer {}", issuer.token(json!({ "sub": "ada", "org_id": org })));

        let order = json!({ "item": "cup" });
        let answer = client.post("/orders").header("Authorization", &of("acme")).json(&order).send().await;
        assert_eq!(answer.status(), 201);
        let path = format!("/orders/{}", answer.json::<Order>().id);
        // The second time, it comes from the cache.
        for _ in 0..2 {
            assert_eq!(client.get(&path).header("Authorization", &of("acme")).send().await.status(), 200);
            assert_eq!(client.get(&path).header("Authorization", &of("bolt")).send().await.status(), 404);
        }
        // Who is signed in, but belongs to nobody.
        assert_eq!(client.get(&path).header("Authorization", &issuer.bearer("ada", &[])).send().await.status(), 403);
        assert_eq!(client.get(&path).header("X-Tenant", "acme").send().await.status(), 401);
        assert_eq!(count(&db).await.unwrap(), [("acme".into(), 1), ("bolt".into(), 0)]);
        test.remove().await;
    }
}
