//! Events between `ironwire-web` applications, with NATS JetStream and
//! PostgreSQL. An event is never lost once its transaction is committed, and
//! has its effect once.
//!
//! - `publish` writes an event into the table `outbox`, in the transaction that
//!   changes the data. Both count, or neither.
//! - `Messaging::start_relay` sends what is in the outbox to NATS, and deletes
//!   an event once NATS has it.
//! - `Messaging::start_consumer` gives each event to a `Handler`, with a
//!   transaction that also writes the ID of the event into the table `inbox`.
//!   NATS sends an event again until it hears that it was handled; the inbox
//!   then shows that it was, and nothing is done twice.
//! - An event that fails too often goes to a stream of its own, with an error
//!   in the log, and does not stop the others.
//! - `EventTables` is the migration that creates the two tables.
//!
//! What a handler does outside its transaction, such as a call to another
//! service, can be done twice. Events can come in another order than they were
//! published in.
//!
//! UNPROVEN, like all of `framework/`.
//!
//! ```no_run
//! use ironwire_data::Database;
//! use ironwire_data::sea_orm::DatabaseTransaction;
//! use ironwire_messaging::{Event, Handler, Messaging, MessagingConfig, publish};
//! use ironwire_web::{AppError, BoxError};
//!
//! struct Welcome;
//!
//! impl Handler for Welcome {
//!     async fn handle(&self, event: &Event, db: &DatabaseTransaction) -> Result<(), AppError> {
//!         let name: String = event.json()?;
//!         // Use `db` for every change.
//!         Ok(())
//!     }
//! }
//!
//! # async fn example(db: Database) -> Result<(), BoxError> {
//! let messaging = Messaging::connect(&MessagingConfig::from_env()?).await?;
//! let relay = messaging.start_relay(db.clone());
//! let welcome = messaging.start_consumer("welcome", "users.created", db.clone(), Welcome);
//!
//! // In a handler of the application:
//! # let created = async || -> Result<(), AppError> {
//! let transaction = db.begin().await?;
//! publish(&transaction, "users.created", &"Ada").await?;
//! transaction.commit().await?;
//! # Ok(()) };
//!
//! // Once the server has stopped:
//! welcome.stop().await;
//! relay.stop().await;
//! # Ok(())
//! # }
//! ```

mod background;
mod config;
mod consumer;
mod event;
mod migration;
mod outbox;
#[cfg(feature = "testing")]
pub mod testing;

pub use background::Background;
pub use config::MessagingConfig;
pub use consumer::Handler;
pub use event::Event;
pub use migration::EventTables;
pub use outbox::publish;

use async_nats::ConnectOptions;
use async_nats::jetstream::stream::{self, DiscardPolicy, StorageType, Stream};
use async_nats::jetstream::{self, Context};
use ironwire_data::Database;
use ironwire_web::BoxError;
use std::sync::Arc;
use std::time::Duration;

/// How long to wait before trying again what failed for want of NATS or of the
/// database.
const PAUSE: Duration = Duration::from_secs(1);

/// A connection to NATS. A clone is the same one.
#[derive(Clone, Debug)]
pub struct Messaging {
    nats: Context,
    config: Arc<MessagingConfig>,
}

impl Messaging {
    /// Connects to NATS. If it does not answer, this goes on trying in the
    /// background: a service can start without it, and accept what it will only
    /// publish later. An error means that a setting makes no sense.
    pub async fn connect(config: &MessagingConfig) -> Result<Messaging, BoxError> {
        config.check()?;
        let mut options = ConnectOptions::new();
        if let Some(file) = &config.credentials {
            options = options.credentials_file(file).await.map_err(|_| "cannot read the credentials for NATS")?;
        }
        options = options.retry_on_initial_connect().event_callback(|event| async move {
            match event {
                async_nats::Event::Connected => tracing::info!("connected to NATS"),
                event => tracing::warn!(event = %event, "the connection to NATS"),
            }
        });
        // An error could repeat a part of the URL, which can have a password.
        let client = options.connect(config.url.as_str()).await.map_err(|_| "cannot use the URL of NATS")?;
        Ok(Messaging { nats: jetstream::new(client), config: Arc::new(config.clone()) })
    }

    /// Sends the events in the outbox of `db` until it is stopped. Every instance
    /// of a service can run one: they take turns.
    pub fn start_relay(&self, db: Database) -> Background {
        let messaging = self.clone();
        Background::start(move |stop| outbox::relay(messaging, db, stop))
    }

    /// Gives the events with this subject to `handler`, one at a time, until it
    /// is stopped. In `subject`, `*` stands for one word, and `>` at the end for
    /// one or more.
    ///
    /// The instances of a service share the events, since they use the same
    /// `name`; another name gets all events of its own. A new name begins with
    /// the oldest event that NATS still has. To handle more events at the same
    /// time, start several with the same name; each needs a connection of the
    /// database.
    ///
    /// # Panics
    ///
    /// If the name is not made of letters, digits, `_` and `-`, or the subject
    /// not of such words with dots between them.
    pub fn start_consumer(&self, name: &str, subject: &str, db: Database, handler: impl Handler) -> Background {
        assert!(event::is_word(name), "{name:?} is no name for a consumer");
        let plain = subject.strip_suffix(".>").unwrap_or(subject);
        let is_pattern = subject == ">" || plain.split('.').all(|it| it == "*" || event::is_word(it));
        assert!(is_pattern, "{subject:?} is no subject");
        let consumer = consumer::Consumer {
            messaging: self.clone(),
            name: name.to_string(),
            subject: subject.to_string(),
            db,
            handler,
        };
        Background::start(move |stop| consumer.run(stop))
    }

    /// The stream of the events, created if there is none. One that is there
    /// already stays as it is.
    async fn events(&self) -> Result<Stream, BoxError> {
        self.stream(self.config.stream.clone(), self.config.max_age).await
    }

    /// The stream of the events that were given up. It keeps them until somebody
    /// deletes them.
    async fn dead(&self) -> Result<Stream, BoxError> {
        self.stream(self.config.dead_stream(), Duration::ZERO).await
    }

    async fn stream(&self, name: String, max_age: Duration) -> Result<Stream, BoxError> {
        let config = stream::Config {
            subjects: vec![format!("{name}.>")],
            name,
            max_age,
            storage: StorageType::File,
            // A stream that is full refuses events, which then stay in the outbox,
            // rather than forget old ones.
            discard: DiscardPolicy::New,
            num_replicas: self.config.replicas,
            ..stream::Config::default()
        };
        Ok(self.nats.get_or_create_stream(config).await?)
    }
}
