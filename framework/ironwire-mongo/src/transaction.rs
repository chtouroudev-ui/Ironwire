//! Several changes, all or none.

use crate::error::Reason;
use crate::{Mongo, MongoError};
use futures_util::future::BoxFuture;
use mongodb::error::{Error, TRANSIENT_TRANSACTION_ERROR, UNKNOWN_TRANSACTION_COMMIT_RESULT};
use mongodb::options::{ReadConcern, WriteConcern};
use mongodb::{ClientSession, Database};
use std::time::Duration;
use tokio::time::{Instant, sleep};

/// Where to run what belongs to a transaction, by `&mut`.
pub struct Transaction {
    pub(crate) session: ClientSession,
    pub(crate) database: Database,
    pub(crate) limit: Duration,
    /// The database gave up on it because of another one.
    again: bool,
}

impl Transaction {
    pub(crate) fn note<R>(&mut self, result: &Result<R, Error>) {
        self.again |= result.as_ref().is_err_and(|it| it.contains_label(TRANSIENT_TRANSACTION_ERROR));
    }

    /// For the driver itself: the session has to go to each operation.
    pub fn driver(&mut self) -> (&Database, &mut ClientSession) {
        (&self.database, &mut self.session)
    }
}

impl Mongo {
    /// Runs `work`, and keeps its changes if it returns `Ok`, and none if it returns
    /// an error, panics, or takes longer than `operation_timeout`.
    ///
    /// ```ignore
    /// db.transaction(move |tx| Box::pin(async move {
    ///     let mut item = ITEMS.find_by_id(&mut *tx, id).await?.ok_or_else(AppError::not_found)?;
    ///     item.stock = item.stock.checked_sub(1).ok_or_else(|| AppError::conflict("There are none left."))?;
    ///     ITEMS.save(&mut *tx, &item).await?;
    ///     ORDERS.insert(tx, &Order::new(id)).await?;
    ///     Ok::<_, AppError>(())
    /// })).await?;
    /// ```
    ///
    /// If another transaction changes the same documents, the database gives up on
    /// one of them, and **`work` runs once more**: it must do nothing that cannot be
    /// undone, such as sending a mail. It goes on to its end if the caller is
    /// dropped.
    ///
    /// The database has to be a replica set, which can be of one server.
    pub async fn transaction<R, E, F>(&self, mut work: F) -> Result<R, E>
    where
        R: Send + 'static,
        E: From<MongoError> + Send + 'static,
        F: for<'a> FnMut(&'a mut Transaction) -> BoxFuture<'a, Result<R, E>> + Send + 'static,
    {
        let (client, database, limit) = (self.client.clone(), self.database.clone(), self.limit);
        let error = |it: Error| E::from(MongoError::from(it));
        self.guarded(async move {
            let end = Instant::now() + limit;
            let session = client.start_session().await.map_err(error)?;
            let mut transaction = Transaction { session, database, limit, again: false };
            for round in 0.. {
                // They would meet again if they all came back at once.
                sleep(Duration::from_millis(u64::min(round * 5, 100))).await;
                let begin = transaction.session.start_transaction().read_concern(ReadConcern::snapshot());
                begin.write_concern(WriteConcern::majority()).await.map_err(error)?;
                transaction.again = false;
                let result = work(&mut transaction).await;
                let late = Instant::now() >= end;
                let value = match result {
                    Ok(value) if !late => value,
                    result => {
                        // If this fails, the database undoes it by itself after a time.
                        let _ = transaction.session.abort_transaction().await;
                        match result {
                            Err(_) if transaction.again && !late => continue,
                            Err(error) => return Err(error),
                            Ok(_) => return Err(MongoError::from(Reason::TooSlow).into()),
                        }
                    }
                };
                loop {
                    let Err(failed) = transaction.session.commit_transaction().await else { return Ok(value) };
                    let late = Instant::now() >= end;
                    if !late && failed.contains_label(TRANSIENT_TRANSACTION_ERROR) {
                        break;
                    }
                    // Whether it counts is not known, and to ask again is safe.
                    if late || !failed.contains_label(UNKNOWN_TRANSACTION_COMMIT_RESULT) {
                        return Err(error(failed));
                    }
                    sleep(Duration::from_millis(50)).await;
                }
            }
            unreachable!("the loop has no end")
        })
        .await
    }
}
