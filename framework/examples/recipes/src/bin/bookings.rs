//! Dates and times, a lock on a row, and a rule that the database keeps: no two at the same time.
//!
//! Needs: ironwire-web, ironwire-data, sea-orm with the feature `with-time` (it lets `sqlx` know
//! `time` too), sea-orm-migration, time with `serde-well-known`, async-trait, serde, tokio; for the tests
//! ironwire-test, ironwire-data with the feature `testing`, serde_json.
//! Settings: DATABASE_URL.

use ironwire_data::{DataConfig, DataError, Database, sqlx};
use ironwire_web::{
    App, AppError, BoxError, Config, Invalid, Json, Path, Router, Server, State, StatusCode, Valid, Validate, get,
};
use sea_orm_migration::prelude::*;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::serde::rfc3339;

/// How many bookings a room may have that are not over.
const MOST: i64 = 3;

struct Rooms;

impl MigrationName for Rooms {
    fn name(&self) -> &str {
        "0001_rooms"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Rooms {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // `btree_gist` comes with PostgreSQL: it lets `EXCLUDE` compare a number too.
        let sql = "CREATE EXTENSION IF NOT EXISTS btree_gist;
        CREATE TABLE rooms (id bigint PRIMARY KEY);
        CREATE TABLE bookings (
            room bigint NOT NULL REFERENCES rooms,
            begins timestamptz NOT NULL,
            ends timestamptz NOT NULL,
            CHECK (begins < ends),
            -- The end does not belong to it: one can begin when another ends.
            EXCLUDE USING gist (room WITH =, tstzrange(begins, ends) WITH &&)
        );
        INSERT INTO rooms VALUES (1), (2)";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }
}

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(Rooms)]
    }
}

/// In JSON, a time is a text as in RFC 3339: `2030-01-31T09:00:00Z`.
#[derive(Deserialize, Serialize)]
struct Booking {
    #[serde(with = "rfc3339")]
    begins: OffsetDateTime,
    #[serde(with = "rfc3339")]
    ends: OffsetDateTime,
}

impl Validate for Booking {
    fn validate(&self, invalid: &mut Invalid) {
        invalid.check(self.begins < self.ends, "ends", "must be after the begin");
        invalid.check(self.begins > OffsetDateTime::now_utc(), "begins", "must not be over");
    }
}

async fn list(State(db): State<Database>, Path(room): Path<i64>) -> Result<Json<Vec<Booking>>, AppError> {
    let rows = sqlx::query_as::<_, (OffsetDateTime, OffsetDateTime)>(
        "SELECT begins, ends FROM bookings WHERE room = $1 AND ends > $2 ORDER BY begins",
    );
    let rows = rows.bind(room).bind(OffsetDateTime::now_utc()).fetch_all(&db).await.map_err(DataError::from)?;
    Ok(Json(rows.into_iter().map(|(begins, ends)| Booking { begins, ends }).collect()))
}

async fn book(
    State(db): State<Database>,
    Path(room): Path<i64>,
    Valid(Json(it)): Valid<Json<Booking>>,
) -> Result<StatusCode, AppError> {
    let mut change = db.pool().begin().await.map_err(DataError::from)?;
    // A rule over several rows: without the lock, two that come at once would both see that there is room.
    // Who comes second waits here for the first to commit.
    let lock = sqlx::query("SELECT 1 FROM rooms WHERE id = $1 FOR UPDATE").bind(room);
    if lock.fetch_optional(&mut *change).await.map_err(DataError::from)?.is_none() {
        return Err(AppError::not_found());
    }
    let count = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM bookings WHERE room = $1 AND ends > now()");
    if count.bind(room).fetch_one(&mut *change).await.map_err(DataError::from)? >= MOST {
        return Err(AppError::conflict("This room has no more bookings to give."));
    }
    // The database itself refuses an overlap, whoever writes. That is a 409 too.
    let insert = sqlx::query("INSERT INTO bookings VALUES ($1, $2, $3)").bind(room).bind(it.begins).bind(it.ends);
    insert.execute(&mut *change).await.map_err(DataError::from)?;
    change.commit().await.map_err(DataError::from)?;
    Ok(StatusCode::CREATED)
}

fn app(db: Database) -> App {
    Router::new().route("/rooms/:id/bookings", get(list).post(book)).with_state(db)
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    let db = Database::connect(&DataConfig::from_env()?).await?;
    db.migrate::<Migrator>().await?;
    Server::new(app(db.clone()), Config::from_env()?).run().await?;
    db.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_data::testing::TestDatabase;
    use ironwire_test::TestClient;
    use serde_json::{Value, json};
    use time::format_description::well_known::Rfc3339;

    #[tokio::test]
    #[ignore = "needs PostgreSQL: scripts/postgres.sh start"]
    async fn no_two_at_the_same_time() {
        let test = TestDatabase::create().await;
        let db = test.connect().await;
        db.migrate::<Migrator>().await.unwrap();
        let client = TestClient::new(app(db));
        let at = |hour: i64| (OffsetDateTime::now_utc() + time::Duration::days(1) + time::Duration::hours(hour)).format(&Rfc3339).unwrap();
        let (nine, ten, eleven) = (at(9), at(10), at(11));
        let book = async |room: i64, begins: &str, ends: &str| {
            let body = json!({ "begins": begins, "ends": ends });
            client.post(&format!("/rooms/{room}/bookings")).json(&body).send().await.status().as_u16()
        };
        // Two at once: one of them.
        let both = tokio::join!(book(1, &nine, &eleven), book(1, &nine, &ten));
        assert!([(201, 409), (409, 201)].contains(&both), "{both:?}");
        assert_eq!(book(2, &nine, &ten).await, 201);
        assert_eq!(book(2, &ten, &eleven).await, 201);
        assert_eq!(book(7, &nine, &ten).await, 404);
        assert_eq!(book(2, &ten, &nine).await, 422);
        assert_eq!(book(2, "2020-01-01T09:00:00Z", &ten).await, 422);
        assert_eq!(client.get("/rooms/2/bookings").send().await.json::<Vec<Value>>().len(), 2);
        test.remove().await;
    }

    #[tokio::test]
    #[ignore = "needs PostgreSQL: scripts/postgres.sh start"]
    async fn no_more_than_there_may_be() {
        let test = TestDatabase::create().await;
        let db = test.connect().await;
        db.migrate::<Migrator>().await.unwrap();
        let client = TestClient::new(app(db));
        let start = OffsetDateTime::now_utc() + time::Duration::days(1);
        let booked = async |hour: i64| {
            let time = |hour| (start + time::Duration::hours(hour)).format(&Rfc3339).unwrap();
            let body = json!({ "begins": time(hour), "ends": time(hour + 1) });
            client.post("/rooms/1/bookings").json(&body).send().await.status().as_u16() == 201
        };
        let all = tokio::join!(booked(1), booked(2), booked(3), booked(4), booked(5));
        let all = [all.0, all.1, all.2, all.3, all.4];
        assert_eq!(all.iter().filter(|it| **it).count(), MOST as usize);
        test.remove().await;
    }
}
