//! What a batch does.

use ironwire_data::DataError;
use ironwire_data::sea_orm::{DatabaseTransaction, TransactionTrait};
use ironwire_web::{AppError, BoxError};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Work that is done in parts.
pub trait Step: Send + Sync + 'static {
    /// Where a part begins: the last ID that was done, a place in a file, a page. It is kept
    /// as JSON, so a new version of the application has to understand the old one.
    type Place: Serialize + DeserializeOwned + Send;

    /// Does the part that begins at `place`, or at the start, and says where the next one
    /// begins; none after the last. A part should take seconds, and not minutes.
    ///
    /// Its effect belongs in `Part::db`: that is committed together with the place. What it
    /// does elsewhere, such as a mail, can be done twice.
    fn part(
        &self,
        place: Option<Self::Place>,
        part: &mut Part,
    ) -> impl Future<Output = Result<Option<Self::Place>, AppError>> + Send;
}

/// One part of the work, in a transaction.
pub struct Part {
    pub(crate) db: DatabaseTransaction,
    pub(crate) items: i64,
    pub(crate) skipped: Vec<(String, String)>,
    /// How many more can be left out, and whether there were more.
    pub(crate) may_skip: u64,
    pub(crate) is_too_much: bool,
}

impl Part {
    /// The transaction of this part.
    pub fn db(&self) -> &DatabaseTransaction {
        &self.db
    }

    /// Counts items that were done without `item`.
    pub fn count(&mut self, items: u64) {
        self.items = self.items.saturating_add_unsigned(items);
    }

    /// Does one item. If that fails, its changes are undone and it is left out, with `name`
    /// and the reason in the table `batch_skips`; the others stay. An error means that more
    /// were left out than `Batch::skip_limit` allows: give it back with `?`.
    ///
    /// Do not put a secret into `name`. The reason is the text of the error.
    pub async fn item<F>(&mut self, name: &str, work: F) -> Result<(), AppError>
    where
        F: AsyncFnOnce(&DatabaseTransaction) -> Result<(), AppError>,
    {
        let inner = self.db.begin().await.map_err(DataError::from)?;
        match work(&inner).await {
            Ok(()) => {
                inner.commit().await.map_err(DataError::from)?;
                self.items += 1;
                Ok(())
            }
            Err(error) => {
                // If the database is gone, that is no fault of the item.
                inner.rollback().await.map_err(DataError::from)?;
                self.skip(name, &reason(&error))
            }
        }
    }

    /// Leaves an item out, as `item` does.
    pub fn skip(&mut self, name: &str, reason: &str) -> Result<(), AppError> {
        if self.skipped.len() as u64 >= self.may_skip {
            // Also if nobody gives the error back.
            self.is_too_much = true;
            return Err(AppError::internal(format!("too many items are left out; the last is {name}: {reason}")));
        }
        self.skipped.push((clean(name), clean(reason)));
        Ok(())
    }
}

/// What PostgreSQL can store, and of a length that somebody can read.
pub(crate) fn clean(text: &str) -> String {
    text.chars().filter(|it| *it != '\0').take(1000).collect()
}

pub(crate) fn reason(error: &AppError) -> String {
    let cause = error.cause().map(ToString::to_string).or(error.detail().map(str::to_string));
    cause.unwrap_or_else(|| error.status().to_string())
}

/// A step of any kind.
#[async_trait::async_trait]
pub(crate) trait AnyStep: Send + Sync {
    async fn part(&self, place: Option<&str>, part: &mut Part) -> Result<Option<String>, BoxError>;
}

pub(crate) struct Typed<S>(pub S);

#[async_trait::async_trait]
impl<S: Step> AnyStep for Typed<S> {
    async fn part(&self, place: Option<&str>, part: &mut Part) -> Result<Option<String>, BoxError> {
        let place = match place {
            Some(text) => {
                let read = serde_json::from_str(text);
                Some(read.map_err(|_| "this version cannot read the place where the last one stopped")?)
            }
            None => None,
        };
        let next = self.0.part(place, part).await.map_err(|it| reason(&it))?;
        Ok(next.map(|it| serde_json::to_string(&it)).transpose()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_texts() {
        assert_eq!(clean("a\0b"), "ab");
        assert_eq!(clean(&"é".repeat(5000)), "é".repeat(1000));
    }
}
