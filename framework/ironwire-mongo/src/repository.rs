//! The documents of one collection.

use crate::error::Reason;
use crate::{Filter, Mongo, MongoError, Page, Transaction};
use futures_util::TryStreamExt;
use futures_util::future::BoxFuture;
use mongodb::bson::{Bson, Document, doc, serialize_to_document};
use mongodb::error::Error;
use mongodb::options::IndexOptions;
use mongodb::{ClientSession, Database, IndexModel};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::marker::PhantomData;
use std::time::Duration;

/// A type whose values are the documents of a collection.
///
/// ```
/// use ironwire_mongo::{Entity, ObjectId, Repository};
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Serialize, Deserialize)]
/// struct Item {
///     #[serde(rename = "_id")]
///     id: ObjectId, // `ObjectId::new()` for a new one
///     name: String,
/// }
///
/// impl Entity for Item {
///     const COLLECTION: &'static str = "items";
///     type Id = ObjectId;
/// }
///
/// const ITEMS: Repository<Item> = Repository::new();
/// ```
///
/// Its field `_id` is the key. An `ObjectId` can be guessed from another: it is no
/// secret.
pub trait Entity: Serialize + DeserializeOwned + Send + Sync + 'static {
    const COLLECTION: &'static str;
    type Id: Into<Bson>;
}

type Operation<R> = Box<
    dyn for<'a> FnOnce(Database, Option<&'a mut ClientSession>, Duration) -> BoxFuture<'a, Result<R, Error>> + Send,
>;

/// Where to run an operation: `&Mongo`, or `&mut Transaction`.
pub trait Target: Sized + sealed::Sealed {
    #[doc(hidden)]
    fn execute<R: Send + 'static>(self, operation: Operation<R>) -> impl Future<Output = Result<R, MongoError>> + Send;
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for &crate::Mongo {}
    impl Sealed for &mut crate::Transaction {}
}

impl Target for &Mongo {
    async fn execute<R: Send + 'static>(self, operation: Operation<R>) -> Result<R, MongoError> {
        let (database, limit) = (self.database.clone(), self.limit);
        self.guarded(async move { Ok(operation(database, None, limit).await?) }).await
    }
}

impl Target for &mut Transaction {
    /// It is in a task already.
    async fn execute<R: Send + 'static>(self, operation: Operation<R>) -> Result<R, MongoError> {
        let result = operation(self.database.clone(), Some(&mut self.session), self.limit).await;
        self.note(&result);
        Ok(result?)
    }
}

/// Finds, inserts, saves and deletes the documents of the collection of `T`.
///
/// Each call takes where to run: `&Mongo`, or the `&mut Transaction` that
/// `Mongo::transaction` gives. For all else, there is `Mongo::run`.
pub struct Repository<T>(PhantomData<fn() -> T>);

impl<T> Default for Repository<T> {
    fn default() -> Self {
        Repository::new()
    }
}

impl<T> Repository<T> {
    pub const fn new() -> Repository<T> {
        Repository(PhantomData)
    }
}

/// With the session of the transaction, if there is one.
macro_rules! run {
    ($action:expr, $session:expr) => {
        match $session {
            Some(session) => $action.session(session).await,
            None => $action.await,
        }
    };
}

fn by_id(id: Bson) -> Document {
    doc! { "_id": { "$eq": id } }
}

/// The document and its key, which it has to have: the driver would make one that
/// the caller does not get to know.
fn document(value: &impl Serialize) -> Result<(Bson, Document), MongoError> {
    let document = serialize_to_document(value).map_err(Error::from)?;
    match document.get("_id") {
        None | Some(Bson::Null) => Err(Reason::NoKey.into()),
        Some(id) => Ok((id.clone(), document)),
    }
}

impl<T: Entity> Repository<T> {
    pub async fn find_by_id(&self, on: impl Target, id: T::Id) -> Result<Option<T>, MongoError> {
        let filter = by_id(id.into());
        on.execute(Box::new(move |database, session, limit| {
            Box::pin(async move {
                let collection = database.collection::<T>(T::COLLECTION);
                run!(collection.find_one(filter).max_time(limit), session)
            })
        }))
        .await
    }

    pub async fn find(&self, on: impl Target, filter: Filter, page: Page) -> Result<Vec<T>, MongoError> {
        // For the database, no documents are all of them.
        if page.limit == 0 {
            return Ok(Vec::new());
        }
        on.execute(Box::new(move |database, session, limit| {
            Box::pin(async move {
                let collection = database.collection::<T>(T::COLLECTION);
                let found = collection.find(filter.into_document()).sort(page.sort).skip(page.skip);
                let found = found.limit(page.limit.into()).max_time(limit);
                match session {
                    Some(session) => found.session(&mut *session).await?.stream(session).try_collect().await,
                    None => found.await?.try_collect().await,
                }
            })
        }))
        .await
    }

    pub async fn count(&self, on: impl Target, filter: Filter) -> Result<u64, MongoError> {
        on.execute(Box::new(move |database, session, limit| {
            Box::pin(async move {
                let collection = database.collection::<T>(T::COLLECTION);
                run!(collection.count_documents(filter.into_document()).max_time(limit), session)
            })
        }))
        .await
    }

    /// Adds a document. If there is one with its key, that is an error, which
    /// becomes 409.
    pub async fn insert(&self, on: impl Target, value: &T) -> Result<(), MongoError> {
        let (_, document) = document(value)?;
        on.execute(Box::new(move |database, session, _| {
            Box::pin(async move {
                let collection = database.collection::<Document>(T::COLLECTION);
                run!(collection.insert_one(document), session).map(|_| ())
            })
        }))
        .await
    }

    /// Writes the document, in the place of the one with its key if there is one.
    pub async fn save(&self, on: impl Target, value: &T) -> Result<(), MongoError> {
        self.write(on, value, Filter::new(), true).await.map(|_| ())
    }

    /// Writes the document in the place of the one with its key. If there is none,
    /// that is an error, which becomes 404.
    pub async fn replace(&self, on: impl Target, value: &T) -> Result<(), MongoError> {
        match self.replace_if(on, value, Filter::new()).await? {
            true => Ok(()),
            false => Err(Reason::Missing.into()),
        }
    }

    /// As `replace`, but only if the one that is there now meets `filter`, and says
    /// whether it did. With a number that each change counts up, no change of
    /// somebody else is lost:
    ///
    /// ```ignore
    /// let old = Filter::new().eq("version", item.version);
    /// item.version += 1;
    /// if !ITEMS.replace_if(&db, &item, old).await? {
    ///     return Err(AppError::conflict("Somebody else has changed it."));
    /// }
    /// ```
    pub async fn replace_if(&self, on: impl Target, value: &T, filter: Filter) -> Result<bool, MongoError> {
        self.write(on, value, filter, false).await
    }

    async fn write(&self, on: impl Target, value: &T, filter: Filter, new: bool) -> Result<bool, MongoError> {
        let (id, document) = document(value)?;
        let mut old = by_id(id);
        old.extend(filter.into_document());
        on.execute(Box::new(move |database, session, _| {
            Box::pin(async move {
                let collection = database.collection::<Document>(T::COLLECTION);
                let written = run!(collection.replace_one(old, document).upsert(new), session)?;
                Ok(written.matched_count > 0)
            })
        }))
        .await
    }

    /// Whether there was such a document.
    pub async fn delete(&self, on: impl Target, id: T::Id) -> Result<bool, MongoError> {
        let filter = by_id(id.into());
        on.execute(Box::new(move |database, session, _| {
            Box::pin(async move {
                let collection = database.collection::<Document>(T::COLLECTION);
                Ok(run!(collection.delete_one(filter), session)?.deleted_count > 0)
            })
        }))
        .await
    }

    /// Makes an index on these fields, unless it is there. Call it at the start of
    /// the application; on a collection with many documents it can take longer than
    /// `operation_timeout`, and then goes on in the database.
    pub async fn index(&self, db: &Mongo, fields: &[&'static str]) -> Result<(), MongoError> {
        self.create_index(db, fields, false).await
    }

    /// As `index`, and no two documents can have the same values of these fields. A
    /// field that is missing counts as one value too.
    pub async fn unique_index(&self, db: &Mongo, fields: &[&'static str]) -> Result<(), MongoError> {
        self.create_index(db, fields, true).await
    }

    async fn create_index(&self, db: &Mongo, fields: &[&'static str], unique: bool) -> Result<(), MongoError> {
        let keys: Document = fields.iter().map(|it| (it.to_string(), Bson::Int32(1))).collect();
        let options = IndexOptions::builder().unique(unique.then_some(true)).build();
        let index = IndexModel::builder().keys(keys).options(options).build();
        db.run(|it| async move { it.collection::<Document>(T::COLLECTION).create_index(index).await }).await?;
        Ok(())
    }
}
