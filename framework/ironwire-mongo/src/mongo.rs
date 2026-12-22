//! The pool of connections.

use crate::error::Reason;
use crate::{MongoConfig, MongoError};
use ironwire_web::BoxError;
use mongodb::bson::doc;
use mongodb::options::{Acknowledgment, ClientOptions};
use mongodb::{Client, Database};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::time::timeout;

/// A MongoDB database. A clone is the same pool.
#[derive(Clone)]
pub struct Mongo {
    pub(crate) client: Client,
    pub(crate) database: Database,
    /// One for each connection. The driver has a queue too, but with no end.
    turns: Arc<Semaphore>,
    size: u32,
    wait: Duration,
    /// For one operation or transaction.
    pub(crate) limit: Duration,
}

impl fmt::Debug for Mongo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mongo").field("database", &self.database.name()).finish_non_exhaustive()
    }
}

impl Mongo {
    /// Connects, and waits for an answer for as long as `pool_timeout`.
    ///
    /// A write counts once a majority of the servers has it, unless the URL says
    /// something else (`w=1`). `w=0`, which does not wait for an answer, is refused.
    pub async fn connect(config: &MongoConfig) -> Result<Mongo, BoxError> {
        // The error of the driver could repeat a part of the URL.
        let parsed = ClientOptions::parse(&config.url).await;
        let mut options = parsed.map_err(|_| "the URL of MongoDB is not valid, or its host is not in the DNS")?;
        let name = options.default_database.clone().ok_or("the URL of MongoDB has no database")?;
        let concern = options.write_concern.get_or_insert_default();
        match &concern.w {
            None => concern.w = Some(Acknowledgment::Majority),
            Some(Acknowledgment::Nodes(0)) => return Err("w=0 is not supported: errors would be lost".into()),
            Some(_) => {}
        }
        options.max_pool_size = Some(config.pool_size);
        options.server_selection_timeout = Some(config.pool_timeout);
        options.connect_timeout = Some(config.pool_timeout);
        let client = Client::with_options(options)?;
        let mongo = Mongo {
            database: client.database(&name),
            client,
            turns: Arc::new(Semaphore::new(config.pool_size as usize)),
            size: config.pool_size,
            wait: config.pool_timeout,
            limit: config.operation_timeout,
        };
        mongo.ping().await?;
        Ok(mongo)
    }

    /// Runs what `Repository` has nothing for, with the driver itself.
    ///
    /// ```ignore
    /// let names = db.run(|it| async move { it.collection::<Item>("items").distinct("name", doc! {}).await }).await?;
    /// ```
    ///
    /// Do not put what a client sent into a filter other than under `$eq`. The
    /// operation goes on if the caller is dropped or it takes too long, so give it
    /// a `max_time`.
    pub async fn run<R, F>(&self, operation: impl FnOnce(Database) -> F) -> Result<R, MongoError>
    where
        R: Send + 'static,
        F: Future<Output = mongodb::error::Result<R>> + Send + 'static,
    {
        let operation = operation(self.database.clone());
        self.guarded(async move { Ok(operation.await?) }).await
    }

    /// Runs it to its end in a task, whatever happens to the caller, and not more of
    /// them at the same time than there are connections.
    pub(crate) async fn guarded<R, E, F>(&self, operation: F) -> Result<R, E>
    where
        R: Send + 'static,
        E: From<MongoError> + Send + 'static,
        F: Future<Output = Result<R, E>> + Send + 'static,
    {
        let failed = |reason: Reason| E::from(MongoError::from(reason));
        let turn = timeout(self.wait, self.turns.clone().acquire_owned()).await;
        let turn = turn.map_err(|_| failed(Reason::Busy))?.map_err(|_| failed(Reason::Stopped))?;
        let task = tokio::spawn(async move {
            let _turn = turn;
            operation.await
        });
        match timeout(self.limit, task).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(failed(Reason::Stopped)),
            Err(_) => Err(failed(Reason::TooSlow)),
        }
    }

    /// Asks the database for an answer, for `Router::ready_check`.
    pub async fn ping(&self) -> Result<(), BoxError> {
        let answer = self.run(|it| async move { it.run_command(doc! { "ping": 1 }).await }).await;
        answer.map(|_| ()).map_err(|error| error.to_string().into())
    }

    /// Lets what runs end, for as long as an operation may take, and closes the
    /// connections. From then on, everything is an error.
    pub async fn close(&self) {
        let _all = timeout(self.limit, self.turns.acquire_many(self.size)).await;
        self.turns.close();
        // One that takes too long still runs, and does not hold this up.
        let _ = timeout(self.wait, self.client.clone().shutdown().immediate(true)).await;
    }
}
