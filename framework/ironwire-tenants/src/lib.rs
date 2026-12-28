//! Several customers in one application, where none sees what belongs to another.
//!
//! ```no_run
//! use ironwire_data::sea_orm::{ConnectionTrait, DbBackend, Statement};
//! use ironwire_data::{DataConfig, DataError, Database};
//! use ironwire_security::Auth;
//! use ironwire_tenants::{Tenant, TenantDatabase, Tenants};
//! use ironwire_web::{AppError, BoxError, FromRef, Router, State, get};
//!
//! #[derive(Clone)]
//! struct Shop {
//!     db: TenantDatabase,
//!     tenants: Tenants,
//! }
//!
//! impl FromRef<Shop> for Tenants {
//!     fn from_ref(shop: &Shop) -> Tenants {
//!         shop.tenants.clone()
//!     }
//! }
//!
//! /// 401 if nobody is signed in, and 403 if they have no customer.
//! async fn count(State(shop): State<Shop>, tenant: Tenant) -> Result<String, AppError> {
//!     let db = shop.db.begin(&tenant).await?;
//!     // There is no `WHERE tenant = ...` that somebody could forget.
//!     let count = Statement::from_string(DbBackend::Postgres, "SELECT count(*) AS count FROM orders");
//!     let row = db.query_one_raw(count).await.map_err(DataError::from)?.ok_or_else(AppError::not_found)?;
//!     Ok(row.try_get::<i64>("", "count").map_err(DataError::from)?.to_string())
//! }
//!
//! # async fn start(auth: Auth) -> Result<(), BoxError> {
//! let db = Database::connect(&DataConfig::from_env()?).await?;
//! // Refuses to start if a table is open to all.
//! let db = TenantDatabase::new(&db, &["public.countries", "public.seaql_migrations"]).await?;
//! let app = Router::new().route("/orders/count", get(count));
//! let app = app.with_state(Shop { db, tenants: Tenants::by_claim(&auth, "org_id") });
//! # let _ = app;
//! # Ok(())
//! # }
//! ```
//!
//! | Where | How |
//! |---|---|
//! | PostgreSQL | `protect` in a migration, then `TenantDatabase::begin` |
//! | a transaction of another module | `tenant.enter(work.db())` |
//! | `ironwire-cache` | `Cache<(Tenant, u64), Order>` |
//! | `ironwire-redis`: values, locks, `SharedCache` | `tenant.key(id)` |
//! | `ironwire-files` | `files.folder("tenants").folder(&tenant.folder())` |
//! | `ironwire-search` | `TenantIndex`, with the feature `search` |
//! | `ironwire-messaging` | `tenant.publish` and `Tenant::receive`, with the feature `messaging` |
//! | `ironwire-limits` | `limit.by(\|it\| Tenant::of(it).map(\|it\| it.key("")))` inside of `tenants.require()` |
//! | `ironwire-idempotency` | `Idempotency::new(&db, Tenant::with_user)` inside of `tenants.require()` |
//! | `ironwire-sse` | a channel `tenant.key("orders")` |
//! | `ironwire-audit` | `entry.tenant(tenant.name())` |
//! | a job, a saga, a command | `Tenant::known(&name)` with a name from a table of the application, then as above |
//!
//! **PostgreSQL holds by itself: a statement that forgets the customer finds nothing.** All else holds only where the program
//! uses the key: nothing checks that a cache or a folder has it.
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.

mod access;
#[cfg(feature = "data")]
mod data;
#[cfg(feature = "messaging")]
mod events;
#[cfg(feature = "search")]
mod search;
mod tenant;

pub use access::{OfTenant, RequireTenant, Tenants};
#[cfg(feature = "data")]
pub use data::{TENANT_COLUMN, TenantDatabase, protect};
#[cfg(feature = "search")]
pub use search::TenantIndex;
pub use tenant::Tenant;
