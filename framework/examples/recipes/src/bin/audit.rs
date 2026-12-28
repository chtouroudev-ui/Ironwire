//! Notes, with a log of who changed what and when, which the application can add to and cannot change.
//!
//! Needs: ironwire-web, ironwire-data, ironwire-audit (feature `security`), ironwire-security, async-trait,
//! sea-orm-migration, serde, serde_json, tokio; for the tests ironwire-test, and the features `testing`.
//! Settings: AUDIT_KEY (`openssl rand -hex 32`; keep a copy as long as the log), those of `tokens.rs`, and two roles of the
//! database: DATABASE_URL is that of `notes_app`, and OWNER_DATABASE_URL that of who makes the tables. Before the first
//! start: `CREATE ROLE notes_app LOGIN PASSWORD '...'`.

use ironwire_audit::{Audit, AuditConfig, AuditTables, Entry, Filter, Record};
use ironwire_data::sea_orm::{ConnectionTrait, DbBackend, Statement};
use ironwire_data::{DataConfig, DataError, Database};
use ironwire_security::{Auth, AuthUser, JwtConfig, JwtVerifier};
use ironwire_web::{
    App, AppError, Body, BoxError, Config, FromRef, Json, Path, RequestId, Router, Server, State, StatusCode, get, put,
};
use sea_orm_migration::prelude::*;
use serde::{Deserialize, Serialize};
use std::time::Duration;

struct Notes;

impl MigrationName for Notes {
    fn name(&self) -> &str {
        "0001_notes"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Notes {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "CREATE TABLE notes (id bigint PRIMARY KEY, title text NOT NULL);
            INSERT INTO notes VALUES (1, 'tea');
            GRANT SELECT, INSERT, UPDATE, DELETE ON notes TO notes_app";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }
}

/// Entries are deleted after two years.
const KEEP: Duration = Duration::from_secs(2 * 366 * 86_400);

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        // The application can add to the log and read it, and have entries deleted that are old enough.
        let log = AuditTables::new().keep(KEEP).for_role("notes_app");
        vec![Box::new(Notes), Box::new(log)]
    }
}

#[derive(Clone)]
struct Desk {
    db: Database,
    audit: Audit,
    auth: Auth,
}

/// `AuthUser` as an argument finds the `Auth` in the state with this.
impl FromRef<Desk> for Auth {
    fn from_ref(desk: &Desk) -> Auth {
        desk.auth.clone()
    }
}

#[derive(Serialize, Deserialize)]
struct Note {
    title: String,
}

/// The change and its entry are in one transaction: both are there, or neither is.
async fn change(
    user: AuthUser,
    request: RequestId,
    State(desk): State<Desk>,
    Path(id): Path<i64>,
    Json(after): Json<Note>,
) -> Result<StatusCode, AppError> {
    let transaction = desk.db.begin().await?;
    // `FOR UPDATE`, or somebody else could change it between the two, and the entry would say something wrong.
    let sql = "SELECT title FROM notes WHERE id = $1 FOR UPDATE";
    let select = Statement::from_sql_and_values(DbBackend::Postgres, sql, [id.into()]);
    let row = transaction.query_one_raw(select).await.map_err(DataError::from)?.ok_or_else(AppError::not_found)?;
    let before = Note { title: row.try_get("", "title").map_err(DataError::from)? };
    let sql = "UPDATE notes SET title = $2 WHERE id = $1";
    let update = Statement::from_sql_and_values(DbBackend::Postgres, sql, [id.into(), after.title.as_str().into()]);
    transaction.execute_raw(update).await.map_err(DataError::from)?;
    // Only the fields that are not the same. One whose name looks like a secret is hidden; for others there is `Audit::hide`.
    let entry = Entry::by(&user, "note.changed").on("note", id).request(&request).changed(&before, &after)?;
    desk.audit.record(&transaction, entry).await?;
    transaction.commit().await.map_err(DataError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Who changed this note, the newest first.
async fn history(user: AuthUser, State(desk): State<Desk>, Path(id): Path<i64>) -> Result<Json<Vec<Record>>, AppError> {
    user.require_role("auditor")?;
    let filter = Filter { kind: Some("note".into()), item: Some(id.to_string()), ..Filter::default() };
    Ok(Json(desk.audit.find(&desk.db, &filter).await?))
}

/// All of it, a line of JSON for each entry, with the hashes that `Audit::verify_export` checks.
async fn export(user: AuthUser, State(desk): State<Desk>) -> Result<Body, AppError> {
    user.require_role("auditor")?;
    desk.audit.export(desk.db.clone(), "", 0)
}

fn app(desk: Desk) -> App {
    Router::new()
        .route("/notes/:id", put(change))
        .route("/notes/:id/history", get(history))
        .route("/audit", get(export))
        .with_state(desk)
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    // Who made the tables can change them, so the application itself is somebody else.
    let owner = Database::connect(&DataConfig::new(std::env::var("OWNER_DATABASE_URL")?)).await?;
    owner.migrate::<Migrator>().await?;
    owner.close().await;
    let db = Database::connect(&DataConfig::from_env()?).await?;
    let audit = Audit::new(AuditConfig::from_env()?)?.keep(KEEP);
    let auth = Auth::new().with_jwt(JwtVerifier::new(JwtConfig::from_env()?)?);
    // Chains new entries each second, and says each hour in the log where the chain is: keep that log somewhere else.
    let chaining = audit.start(db.clone());
    // For a job each night: `audit.verify(&db, "", known)` says whether the log is what was written, with one of those as `known`.
    Server::new(app(Desk { db: db.clone(), audit, auth }), Config::from_env()?).run().await?;
    chaining.stop().await;
    db.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_data::sqlx;
    use ironwire_data::testing::TestDatabase;
    use ironwire_security::testing::TestIssuer;
    use ironwire_test::TestClient;
    use serde_json::json;

    #[tokio::test]
    #[ignore = "needs TEST_DATABASE_URL"]
    async fn who_changed_the_note() {
        let test = TestDatabase::create().await;
        let role = "DO $$ BEGIN CREATE ROLE notes_app LOGIN PASSWORD 'only-for-tests';
            EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; END $$";
        test.admin(role).await;
        let owner = test.connect().await;
        owner.migrate::<Migrator>().await.unwrap();
        let (_, server) = test.config.url.rsplit_once('@').unwrap();
        let config = DataConfig::new(format!("postgres://notes_app:only-for-tests@{server}"));
        let db = Database::connect(&config).await.unwrap();
        let audit = Audit::new(AuditConfig::new("k".repeat(32))).unwrap();
        let issuer = TestIssuer::start().await;
        let client = TestClient::new(app(Desk { db: db.clone(), audit: audit.clone(), auth: issuer.auth() }));
        let (ada, bob) = (issuer.bearer("ada", &[]), issuer.bearer("bob", &["auditor"]));

        let put = client.put("/notes/1").header("Authorization", &ada).header("X-Request-Id", "r-1");
        assert_eq!(put.json(&json!({ "title": "coffee" })).send().await.status(), 204);
        assert_eq!(client.get("/notes/1/history").header("Authorization", &ada).send().await.status(), 403);
        let history = client.get("/notes/1/history").header("Authorization", &bob).send().await;
        let [entry] = &history.json::<Vec<serde_json::Value>>()[..] else { panic!("{}", history.text()) };
        assert_eq!((&entry["actor"], &entry["request"]), (&json!("ada"), &json!("r-1")));
        assert_eq!(entry["changes"], r#"{"title":{"from":"tea","to":"coffee"}}"#);

        // The application cannot take it back.
        let refused = sqlx::query("DELETE FROM audit_log").execute(db.pool()).await.unwrap_err();
        assert!(refused.to_string().contains("permission denied"), "{refused}");
        audit.chain(&db).await.unwrap();
        assert_eq!(audit.verify(&db, "", None).await.unwrap().unwrap().first, 1);
        let export = client.get("/audit").header("Authorization", &bob).send().await;
        assert!(audit.verify_export(export.text().as_bytes(), None, None).unwrap().is_ok());
        db.close().await;
        owner.close().await;
        test.remove().await;
    }
}
