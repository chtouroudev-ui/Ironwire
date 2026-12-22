//! The rows of one table.

use crate::DataError;
use sea_orm::{ActiveModelBehavior, ActiveModelTrait, ConnectionTrait, EntityTrait, IntoActiveModel, ModelTrait, PrimaryKeyTrait};
use std::marker::PhantomData;

type Key<T> = <<<T as ModelTrait>::Entity as EntityTrait>::PrimaryKey as PrimaryKeyTrait>::ValueType;
type Active<T> = <<T as ModelTrait>::Entity as EntityTrait>::ActiveModel;

/// Finds, saves and deletes the rows of a table by their primary key. `T` is
/// the model of a SeaORM entity, and `ID` the type of its key.
///
/// ```ignore
/// const ITEMS: Repository<item::Model, i64> = Repository::new();
///
/// let item = ITEMS.find_by_id(db.orm(), 7).await?.ok_or_else(AppError::not_found)?;
/// ```
///
/// Each call takes where to run: `Database::orm`, or a transaction. For other
/// queries, use the entity itself: `item::Entity::find().filter(...)`.
pub struct Repository<T, ID>(PhantomData<fn(ID) -> T>);

impl<T, ID> Default for Repository<T, ID> {
    fn default() -> Self {
        Repository::new()
    }
}

impl<T, ID> Repository<T, ID> {
    pub const fn new() -> Repository<T, ID> {
        Repository(PhantomData)
    }
}

impl<T, E, ID> Repository<T, ID>
where
    E: EntityTrait<Model = T>,
    T: ModelTrait<Entity = E> + IntoActiveModel<E::ActiveModel>,
    E::ActiveModel: ActiveModelBehavior + Send,
    ID: Into<Key<T>>,
{
    pub async fn find_by_id(&self, db: &impl ConnectionTrait, id: ID) -> Result<Option<T>, DataError> {
        Ok(E::find_by_id(id).one(db).await?)
    }

    /// Inserts a row, or updates it if `row` has a key, and returns it as the
    /// database has it now.
    ///
    /// `row` is a model, of which every field is written, or an `ActiveModel`, of
    /// which those are that have a value. To insert a row, leave the key
    /// `NotSet`. An update of a row that does not exist is an error, which
    /// becomes 404.
    pub async fn save(&self, db: &impl ConnectionTrait, row: impl IntoActiveModel<Active<T>>) -> Result<T, DataError> {
        let row = row.into_active_model();
        Ok(if row.get_primary_key_value().is_some() {
            // A model does not know which of its fields changed.
            row.reset_all().update(db).await?
        } else {
            row.insert(db).await?
        })
    }

    /// Whether there was such a row.
    pub async fn delete(&self, db: &impl ConnectionTrait, id: ID) -> Result<bool, DataError> {
        Ok(E::delete_by_id(id).exec(db).await?.rows_affected > 0)
    }
}
