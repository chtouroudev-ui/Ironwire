//! Photos that signed-in users send, and see again through links that end. Each goes to the store while it arrives, and
//! is never whole in memory.
//!
//! Needs: ironwire-web, ironwire-data, ironwire-files, ironwire-security, async-trait, sea-orm-migration, serde, tokio;
//! for the tests ironwire-test, serde_json, and the feature `testing` of ironwire-data and ironwire-security.
//! Settings: DATABASE_URL, those of `tokens.rs`, and FILES_DIR with FILES_KEY (`openssl rand -hex 32`) for a disk, or
//! FILES_S3_BUCKET, FILES_S3_ACCESS_KEY, FILES_S3_SECRET_KEY and, if it is not Amazon's, FILES_S3_ENDPOINT.

use ironwire_data::{DataConfig, DataError, Database, sqlx};
use ironwire_files::{Files, FilesConfig, Saved, Upload, Uploads, download};
use ironwire_security::{Auth, AuthUser, JwtConfig, JwtVerifier};
use ironwire_web::{App, AppError, BoxError, Config, FromRef, Json, Path, Router, Server, State, StatusCode, delete, get, post};
use sea_orm_migration::prelude::*;
use std::time::Duration;

struct Photos;

impl MigrationName for Photos {
    fn name(&self) -> &str {
        "0001_photos"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Photos {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // `file` is a `Saved`. The store has only the bytes.
        let sql = "CREATE TABLE photos (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, owner text NOT NULL,
            key text NOT NULL UNIQUE, file text NOT NULL)";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }
}

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(Photos)]
    }
}

#[derive(Clone)]
struct Album {
    db: Database,
    files: Files,
    uploads: Uploads,
    auth: Auth,
}

impl FromRef<Album> for Auth {
    fn from_ref(album: &Album) -> Auth {
        album.auth.clone()
    }
}

impl FromRef<Album> for Files {
    fn from_ref(album: &Album) -> Files {
        album.files.clone()
    }
}

impl FromRef<Album> for Uploads {
    fn from_ref(album: &Album) -> Uploads {
        album.uploads.clone()
    }
}

fn owner(user: &AuthUser) -> String {
    format!("{} {}", user.issuer(), user.subject())
}

/// `<form method="post" enctype="multipart/form-data"><input type="file" name="photo" multiple>`
async fn add(user: AuthUser, State(album): State<Album>, mut form: Upload) -> Result<(StatusCode, Json<Vec<i64>>), AppError> {
    let mut ids = Vec::new();
    while let Some(part) = form.next().await? {
        // A field that is no file: `part.name()` and `part.text().await?`.
        if !part.is_file() {
            continue;
        }
        let photo = album.files.save(part).await?;
        let sql = "INSERT INTO photos (owner, key, file) VALUES ($1, $2, $3) RETURNING id";
        let file = serde_json::to_string(&photo).map_err(AppError::internal)?;
        let id = sqlx::query_scalar(sql).bind(owner(&user)).bind(&photo.key).bind(file);
        ids.push(id.fetch_one(&album.db).await.map_err(DataError::from)?);
    }
    Ok((StatusCode::CREATED, Json(ids)))
}

/// The photo of this user, or a 404.
async fn find(album: &Album, user: &AuthUser, id: i64) -> Result<Saved, AppError> {
    let sql = "SELECT file FROM photos WHERE id = $1 AND owner = $2";
    let file = sqlx::query_scalar::<_, String>(sql).bind(id).bind(owner(user));
    let file = file.fetch_optional(&album.db).await.map_err(DataError::from)?.ok_or_else(AppError::not_found)?;
    serde_json::from_str(&file).map_err(AppError::internal)
}

/// Whoever has the link sees the photo for five minutes, without a sign-in.
async fn link(user: AuthUser, State(album): State<Album>, Path(id): Path<i64>) -> Result<String, AppError> {
    let photo = find(&album, &user, id).await?;
    album.files.link(&photo, Duration::from_secs(300)).await
}

async fn remove(user: AuthUser, State(album): State<Album>, Path(id): Path<i64>) -> Result<StatusCode, AppError> {
    let photo = find(&album, &user, id).await?;
    let forget = sqlx::query("DELETE FROM photos WHERE id = $1").bind(id);
    forget.execute(&album.db).await.map_err(DataError::from)?;
    // After the row: the other way round, there could be a row without its file.
    album.files.remove(&photo.key).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Removes the files that no row knows, such as after a kill between the two. For a job, once a day.
async fn sweep(album: &Album) -> Result<u64, AppError> {
    let known = async |keys: &[String]| {
        let known = sqlx::query_scalar::<_, String>("SELECT key FROM photos WHERE key = ANY($1)").bind(keys);
        Ok(known.fetch_all(album.db.pool()).await.map_err(DataError::from)?)
    };
    album.files.sweep(Duration::from_secs(3600), known).await
}

fn app(album: Album) -> App {
    Router::new()
        // Without `streamed` the whole form is in memory first, up to MAX_BODY_BYTES.
        .route("/photos", post(add).streamed(Duration::from_secs(600)))
        .route("/photos/:id/link", get(link))
        .route("/photos/:id", delete(remove))
        .route_layer(album.auth.require_user())
        // Where the links of a disk lead (FILES_LINKS). After the `route_layer`: they need no sign-in.
        .route("/files", get(download))
        .with_state(album)
}

fn uploads() -> Uploads {
    // What a file is, its first bytes say. Anything else is a 415.
    Uploads::of(&["image/png", "image/jpeg", "image/webp"]).max_file(10 << 20).max_files(20).max_total(100 << 20)
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    let db = Database::connect(&DataConfig::from_env()?).await?;
    db.migrate::<Migrator>().await?;
    let auth = Auth::new().with_jwt(JwtVerifier::new(JwtConfig::from_env()?)?);
    let album = Album { db: db.clone(), files: Files::new(FilesConfig::from_env()?)?, uploads: uploads(), auth };
    // Once at the start. For each night, see `jobs.rs`.
    sweep(&album).await?;
    Server::new(app(album), Config::from_env()?).run().await?;
    db.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_data::testing::TestDatabase;
    use ironwire_files::DiskConfig;
    use ironwire_security::testing::TestIssuer;
    use ironwire_test::TestClient;

    #[tokio::test]
    #[ignore = "needs TEST_DATABASE_URL"]
    async fn a_photo_of_ada() {
        let test = TestDatabase::create().await;
        let db = test.connect().await;
        db.migrate::<Migrator>().await.unwrap();
        let dir = std::env::temp_dir().join(format!("photos-{}", std::process::id()));
        let files = Files::new(FilesConfig::Disk(DiskConfig::new(&dir, "k".repeat(32)))).unwrap();
        let issuer = TestIssuer::start().await;
        let album = Album { db, files, uploads: uploads(), auth: issuer.auth() };
        let client = TestClient::new(app(album.clone()));
        let (ada, bob) = (issuer.bearer("ada", &[]), issuer.bearer("bob", &[]));
        let send = |data: &str| {
            let head = "Content-Disposition: form-data; name=\"photo\"; filename=\"tea.png\"";
            let request = client.post("/photos").header("Authorization", &ada);
            let request = request.header("Content-Type", "multipart/form-data; boundary=x");
            request.body(format!("--x\r\n{head}\r\n\r\n{data}\r\n--x--\r\n")).send()
        };
        let text = "not a photo";
        assert_eq!(send(text).await.status(), 415);
        let webp = "RIFF\0\0\0\0WEBPVP8 ";
        let answer = send(webp).await;
        assert_eq!((answer.status().as_u16(), answer.text()), (201, "[1]"));

        let link = client.get("/photos/1/link").header("Authorization", &ada).send().await;
        let photo = client.get(link.text()).send().await;
        assert_eq!((photo.text(), photo.header("content-type")), (webp, "image/webp"));
        assert_eq!(client.get("/photos/1/link").header("Authorization", &bob).send().await.status(), 404);
        assert_eq!(client.delete("/photos/1").header("Authorization", &ada).send().await.status(), 204);
        assert_eq!(client.get(link.text()).send().await.status(), 404);
        assert_eq!(sweep(&album).await.unwrap(), 0);
        std::fs::remove_dir_all(dir).unwrap();
        test.remove().await;
    }
}
