//! Events between `ironwire-web` applications, with PostgreSQL and NATS JetStream,
//! RabbitMQ (feature `rabbitmq`) or Kafka (feature `kafka`). An event is never lost once its transaction is committed, and
//! has its effect once.
//!
//! - `publish` writes an event into the table `outbox`, in the transaction that
//!   changes the data. Both count, or neither.
//! - `Messaging::start_relay` sends what is in the outbox to the broker, and deletes
//!   an event once that has it.
//! - `Messaging::start_consumer` gives each event to a `Handler`, with a
//!   transaction that also writes the ID of the event into the table `inbox`.
//!   The broker sends an event again until it hears that it was handled; the inbox
//!   then shows that it was, and nothing is done twice.
//! - An event that fails too often goes to a stream or queue of its own, with an error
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
mod broker;
#[cfg(feature = "nats")]
mod config;
mod consumer;
mod event;
#[cfg(feature = "kafka")]
mod kafka;
mod migration;
#[cfg(feature = "nats")]
mod nats;
mod outbox;
#[cfg(feature = "rabbitmq")]
mod rabbitmq;
#[cfg(feature = "testing")]
pub mod testing;

pub use background::Background;
#[doc(hidden)]
pub use background::Stop;
#[cfg(feature = "nats")]
pub use config::MessagingConfig;
pub use consumer::Handler;
pub use event::Event;
#[cfg(feature = "kafka")]
pub use kafka::KafkaConfig;
pub use migration::EventTables;
pub use outbox::publish;
#[cfg(feature = "rabbitmq")]
pub use rabbitmq::RabbitConfig;

use broker::{Broker, Rules};
use ironwire_data::Database;
use std::sync::Arc;
use std::time::Duration;

/// How long to wait before trying again what failed for want of the broker or of the
/// database.
const PAUSE: Duration = Duration::from_secs(1);

/// A connection to what carries the events. A clone is the same one.
#[derive(Clone, Debug)]
pub struct Messaging {
    broker: Arc<dyn Broker>,
    rules: Rules,
}

impl Messaging {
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
    /// the oldest event that NATS or Kafka still has; with RabbitMQ, with the next one. To handle more events at the same
    /// time, start several with the same name; each needs a connection of the
    /// database.
    ///
    /// # Panics
    ///
    /// If the name is not made of letters, digits, `_` and `-`, or the subject
    /// not of such words with dots between them.
    pub fn start_consumer(&self, name: &str, subject: &str, db: Database, handler: impl Handler) -> Background {
        assert!(event::is_word(name), "{name:?} is no name for a consumer: use letters, digits, `_` and `-`");
        let plain = subject.strip_suffix(".>").unwrap_or(subject);
        let is_pattern = subject == ">" || plain.split('.').all(|it| it == "*" || event::is_word(it));
        assert!(is_pattern, "{subject:?} is no subject: use words with dots between them, `*` for any word, `>` at the end for all others");
        let consumer = consumer::Consumer {
            messaging: self.clone(),
            name: name.to_string(),
            subject: subject.to_string(),
            db,
            handler,
        };
        Background::start(move |stop| consumer.run(stop))
    }
}
