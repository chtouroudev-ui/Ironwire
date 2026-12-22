//! Notes: the table, and what each route does.

use ironwire_data::{DataError, Database, Repository};
use ironwire_web::{AppError, Invalid, IntoResponse, Json, Path, Query, State, StatusCode, Valid, Validate};
use sea_orm::ActiveValue::{NotSet, Set, Unchanged};
use sea_orm::entity::prelude::*;
use sea_orm::{QueryOrder, QuerySelect};
use sea_orm_migration::prelude::{MigrationName, MigrationTrait, SchemaManager, async_trait};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize)]
#[sea_orm(table_name = "notes")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub title: String,
    pub text: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

const NOTES: Repository<Model, i64> = Repository::new();

pub struct CreateNotes;

impl MigrationName for CreateNotes {
    fn name(&self) -> &str {
        "0001_create_notes"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for CreateNotes {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "CREATE TABLE notes (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            title text NOT NULL,
            text text NOT NULL
        )";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared("DROP TABLE notes").await?;
        Ok(())
    }
}

/// A note as a client sends it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteBody {
    title: String,
    #[serde(default)]
    text: String,
}

impl Validate for NoteBody {
    fn validate(&self, invalid: &mut Invalid) {
        for (field, text, least, most) in [("title", &self.title, 1, 200), ("text", &self.text, 0, 10_000)] {
            let length = text.chars().count();
            invalid.check((least..=most).contains(&length), field, &format!("must have {least} to {most} characters"));
            // PostgreSQL cannot store it.
            invalid.check(!text.contains('\0'), field, "must not have the character U+0000");
        }
    }
}

/// The notes after an ID, so that a page costs the same however far it is.
#[derive(Deserialize)]
pub struct Page {
    #[serde(default)]
    after: i64,
}

pub async fn list(State(db): State<Database>, Query(page): Query<Page>) -> Result<Json<Vec<Model>>, AppError> {
    let notes = Entity::find().filter(Column::Id.gt(page.after)).order_by_asc(Column::Id).limit(50);
    Ok(Json(notes.all(db.orm()).await.map_err(DataError::from)?))
}

pub async fn create(
    State(db): State<Database>,
    Valid(Json(body)): Valid<Json<NoteBody>>,
) -> Result<impl IntoResponse, AppError> {
    let note = ActiveModel { id: NotSet, title: Set(body.title), text: Set(body.text) };
    let note = NOTES.save(db.orm(), note).await?;
    Ok((StatusCode::CREATED, [("location", format!("/notes/{}", note.id))], Json(note)))
}

pub async fn show(State(db): State<Database>, Path(id): Path<i64>) -> Result<Json<Model>, AppError> {
    NOTES.find_by_id(db.orm(), id).await?.map(Json).ok_or_else(AppError::not_found)
}

pub async fn replace(
    State(db): State<Database>,
    Path(id): Path<i64>,
    Valid(Json(body)): Valid<Json<NoteBody>>,
) -> Result<Json<Model>, AppError> {
    let note = ActiveModel { id: Unchanged(id), title: Set(body.title), text: Set(body.text) };
    Ok(Json(NOTES.save(db.orm(), note).await?))
}

pub async fn delete(State(db): State<Database>, Path(id): Path<i64>) -> Result<StatusCode, AppError> {
    if NOTES.delete(db.orm(), id).await? { Ok(StatusCode::NO_CONTENT) } else { Err(AppError::not_found()) }
}
