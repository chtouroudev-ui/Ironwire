//! From NATS to a transaction.

use crate::background::Stop;
use crate::event::Event;
use crate::outbox::is_too_long;
use crate::{Messaging, PAUSE};
use async_nats::jetstream::consumer::{AckPolicy, PullConsumer, pull};
use async_nats::jetstream::message::PublishMessage;
use async_nats::jetstream::{AckKind, Message};
use futures_util::{FutureExt, StreamExt};
use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, Statement};
use ironwire_data::{DataError, Database, sqlx};
use ironwire_web::trace::adopt;
use ironwire_web::{AppError, BoxError};
use std::panic::AssertUnwindSafe;
use std::time::{Duration, Instant};
use tracing::Instrument;

/// How long NATS lets a request for an event wait.
const WAIT: Duration = Duration::from_secs(5);

/// How often to delete what is old from the inbox.
const CLEANING: Duration = Duration::from_secs(3600);

/// When to look again at an event that cannot be put aside.
const MUCH_LATER: Duration = Duration::from_secs(3600);

/// What to do about an event.
pub trait Handler: Send + Sync + 'static {
    /// Handles one event. Its effect belongs in `db`: that is committed if this
    /// succeeds, together with the note that the event was handled, and undone if
    /// it fails, panics or takes too long; then the event comes again.
    fn handle(&self, event: &Event, db: &DatabaseTransaction) -> impl Future<Output = Result<(), AppError>> + Send;
}

/// What became of an event.
enum Outcome {
    Done,
    /// It had its effect before.
    Known,
    Failed(String),
    /// There was no time for it.
    Stopped,
}

pub(crate) struct Consumer<H> {
    pub messaging: Messaging,
    pub name: String,
    pub subject: String,
    pub db: Database,
    pub handler: H,
}

impl<H: Handler> Consumer<H> {
    pub async fn run(self, mut stop: Stop) {
        while let Err(error) = self.session(&mut stop).await {
            tracing::warn!(consumer = self.name, error = %error, "cannot get events for now");
            if stop.wait_for(PAUSE).await {
                break;
            }
        }
        // The last acknowledgements may still wait to be sent.
        let _ = tokio::time::timeout(PAUSE, self.messaging.nats.client().flush()).await;
    }

    /// Handles events until it is stopped, or NATS fails.
    async fn session(&self, stop: &mut Stop) -> Result<(), BoxError> {
        let config = &self.messaging.config;
        let stream = self.messaging.events().await?;
        let max_age = stream.cached_info().config.max_age;
        let consumer = pull::Config {
            durable_name: Some(self.name.clone()),
            filter_subject: format!("{}.{}", config.stream, self.subject),
            ack_policy: AckPolicy::Explicit,
            ack_wait: config.timeout + Duration::from_secs(10),
            // `settle` counts: NATS would only stop to deliver an event, and tell
            // nobody.
            max_deliver: -1,
            ..pull::Config::default()
        };
        let consumer: PullConsumer = stream.create_consumer(consumer).await?;
        let mut cleaned: Option<Instant> = None;
        loop {
            if cleaned.is_none_or(|it| it.elapsed() > CLEANING) {
                cleaned = Some(Instant::now());
                self.clean(max_age).await;
            }
            let next = tokio::select! {
                biased;
                () = stop.wait() => return Ok(()),
                next = next(&consumer) => next?,
            };
            if let Some(message) = next {
                self.settle(message, stop).await?;
            }
        }
    }

    /// Forgets the events that NATS has long deleted, and so cannot deliver.
    async fn clean(&self, max_age: Duration) {
        if max_age.is_zero() {
            return;
        }
        let sql = "DELETE FROM inbox WHERE consumer = $1 AND handled_at < now() - make_interval(secs => $2)";
        let delete = sqlx::query(sql).bind(&self.name).bind(max_age.as_secs_f64() * 2.0);
        if let Err(error) = delete.execute(self.db.pool()).await {
            tracing::warn!(consumer = self.name, error = %error, "cannot clean the inbox");
        }
    }

    /// Handles an event, and tells NATS what became of it.
    async fn settle(&self, message: Message, stop: &mut Stop) -> Result<(), BoxError> {
        let config = &self.messaging.config;
        let tries = u32::try_from(message.info()?.delivered).unwrap_or(u32::MAX);
        let Some(event) = Event::read(&message, &config.stream) else {
            return self.give_up(&message, None, "it is no event of `publish`").await;
        };
        if tries > config.max_deliveries {
            // It was tried this often, and nobody lived to say how that went.
            return self.give_up(&message, Some(&event), "its handler never finished").await;
        }
        let span = tracing::info_span!(
            "event",
            otel.name = format!("process {}", event.subject),
            otel.kind = "consumer",
            otel.status_code = tracing::field::Empty,
            messaging.system = "nats",
            messaging.destination.name = event.subject,
            messaging.consumer.group.name = self.name,
            messaging.message.id = event.id,
            tries,
        );
        adopt(&span, &event.trace);
        let outcome = self.apply(&message, &event, stop).instrument(span.clone()).await;
        let kind = match outcome {
            Outcome::Done => AckKind::Ack,
            Outcome::Known => {
                tracing::debug!(parent: &span, "an event came again");
                AckKind::Ack
            }
            Outcome::Stopped => AckKind::Nak(None),
            Outcome::Failed(error) => {
                span.record("otel.status_code", "ERROR");
                if tries >= config.max_deliveries {
                    return self.give_up(&message, Some(&event), &error).instrument(span).await;
                }
                tracing::warn!(parent: &span, error, "an event failed, and will be tried again");
                AckKind::Nak(Some(config.pause_after(tries)))
            }
        };
        message.ack_with(kind).await
    }

    /// Runs the handler, unless it has handled this event before.
    async fn apply(&self, message: &Message, event: &Event, stop: &mut Stop) -> Outcome {
        let transaction = loop {
            match self.db.begin().await {
                Ok(transaction) => break transaction,
                // It is no fault of the event, and no reason to give it up.
                Err(error) => tracing::warn!(error = %error, "an event waits for the database"),
            }
            let _ = message.ack_with(AckKind::Progress).await;
            if stop.wait_for(PAUSE).await {
                return Outcome::Stopped;
            }
        };
        // If another instance handles the same event now, this waits for it.
        let sql = "INSERT INTO inbox (consumer, event_id) VALUES ($1, $2) ON CONFLICT DO NOTHING";
        let values = [self.name.clone().into(), event.id.clone().into()];
        match transaction.execute_raw(Statement::from_sql_and_values(DbBackend::Postgres, sql, values)).await {
            Ok(result) if result.rows_affected() == 0 => return Outcome::Known,
            Ok(_) => {}
            Err(error) => return Outcome::Failed(DataError::from(error).to_string()),
        }
        let work = AssertUnwindSafe(self.handler.handle(event, &transaction)).catch_unwind();
        match tokio::time::timeout(self.messaging.config.timeout, work).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => {
                let cause = error.cause().map(ToString::to_string);
                let text = cause.or(error.detail().map(str::to_string));
                return Outcome::Failed(text.unwrap_or_else(|| error.status().to_string()));
            }
            Ok(Err(_)) => return Outcome::Failed("the handler panicked".to_string()),
            Err(_) => return Outcome::Failed("the handler took too long".to_string()),
        }
        match transaction.commit().await {
            Ok(()) => Outcome::Done,
            // It may have been committed. Then the inbox knows it.
            Err(error) => Outcome::Failed(error.to_string()),
        }
    }

    /// Moves an event to the stream of those that failed too often.
    async fn give_up(&self, message: &Message, event: Option<&Event>, reason: &str) -> Result<(), BoxError> {
        let config = &self.messaging.config;
        let dead = config.dead_stream();
        let (id, headers) = match event {
            Some(event) => (event.id.as_str(), event.headers(&format!("{}.{}", self.name, event.id))),
            None => ("none", message.headers.clone().unwrap_or_default()),
        };
        let place = message.subject.as_str().strip_prefix(config.stream.as_str()).unwrap_or_default();
        self.messaging.dead().await?;
        let copy = PublishMessage::build().payload(message.payload.clone()).headers(headers);
        let subject = format!("{dead}.{}{place}", self.name);
        let result = match self.messaging.nats.send_publish(subject, copy).await {
            Ok(answer) => answer.await.map(drop),
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            if !is_too_long(&error) {
                return Err(error.into());
            }
            // The copy has longer headers. The event itself is still in its
            // stream, and must not hold up the others.
            let what = "an event failed, and is too long for the stream of those that were given up";
            tracing::error!(consumer = self.name, id, reason, stream = dead, "{what}");
            return message.ack_with(AckKind::Nak(Some(MUCH_LATER))).await;
        }
        tracing::error!(consumer = self.name, id, reason, stream = dead, "an event was given up");
        message.ack_with(AckKind::Term).await
    }
}

/// Asks for one event. None if there is none for some time, and an error if NATS
/// does not know this consumer any more.
///
/// Only one, since the time in which NATS wants to hear about an event begins
/// when it is delivered, not when its turn comes.
async fn next(consumer: &PullConsumer) -> Result<Option<Message>, BoxError> {
    let mut messages = consumer.batch().max_messages(1).expires(WAIT).messages().await?;
    messages.next().await.transpose()
}
