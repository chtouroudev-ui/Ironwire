//! From the broker to a transaction.

use crate::background::Stop;
use crate::broker::Delivery;
use crate::event::Event;
use crate::{Messaging, PAUSE};
use futures_util::FutureExt;
use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, Statement};
use ironwire_data::{DataError, Database, sqlx};
use ironwire_web::measure::{self, Level};
use ironwire_web::trace::adopt;
use ironwire_web::{AppError, BoxError};
use std::panic::AssertUnwindSafe;
use std::time::{Duration, Instant};
use tracing::Instrument;

/// How often to delete what is old from the inbox.
const CLEANING: Duration = Duration::from_secs(3600);

/// How often to ask the broker how many events wait.
const COUNTING: Duration = Duration::from_secs(15);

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
        let _ = tokio::time::timeout(PAUSE, self.messaging.broker.flush()).await;
    }

    /// Handles events until it is stopped, or the broker fails.
    async fn session(&self, stop: &mut Stop) -> Result<(), BoxError> {
        let mut events = self.messaging.broker.subscribe(&self.name, &self.subject).await?;
        let mut cleaned: Option<Instant> = None;
        let lag = Level::new(&measure::EVENTS_LAG, vec![("messaging.consumer.group.name", self.name.clone().into())]);
        let mut counted: Option<Instant> = None;
        loop {
            if cleaned.is_none_or(|it| it.elapsed() > CLEANING) {
                cleaned = Some(Instant::now());
                if let Some(memory) = events.memory() {
                    self.clean(memory).await;
                }
            }
            if counted.is_none_or(|it| it.elapsed() > COUNTING) {
                counted = Some(Instant::now());
                match events.lag().await {
                    Ok(count) => lag.set(count as f64),
                    Err(error) => {
                        lag.set(None);
                        tracing::debug!(consumer = self.name, %error, "cannot ask how many events wait");
                    }
                }
            }
            let next = tokio::select! {
                biased;
                () = stop.wait() => return Ok(()),
                next = events.next() => next?,
            };
            if let Some(delivery) = next {
                self.settle(&*delivery, stop).await?;
            }
        }
    }

    /// Forgets the events that the broker cannot deliver any more.
    async fn clean(&self, memory: Duration) {
        let sql = "DELETE FROM inbox WHERE consumer = $1 AND handled_at < now() - make_interval(secs => $2)";
        let delete = sqlx::query(sql).bind(&self.name).bind(memory.as_secs_f64() * 2.0);
        if let Err(error) = delete.execute(self.db.pool()).await {
            tracing::warn!(consumer = self.name, error = %error, "cannot clean the inbox");
        }
    }

    /// Handles an event, and tells the broker what became of it.
    async fn settle(&self, delivery: &dyn Delivery, stop: &mut Stop) -> Result<(), BoxError> {
        let rules = &self.messaging.rules;
        let tries = delivery.tries();
        let Some(event) = delivery.event() else {
            return self.give_up(delivery, None, "it is no event of `publish`").await;
        };
        if tries > rules.max_deliveries {
            // It was tried this often, and nobody lived to say how that went.
            return self.give_up(delivery, Some(&event), "its handler never finished").await;
        }
        let span = tracing::info_span!(
            "event",
            otel.name = format!("process {}", event.subject),
            otel.kind = "consumer",
            otel.status_code = tracing::field::Empty,
            messaging.system = self.messaging.broker.name(),
            messaging.destination.name = event.subject,
            messaging.consumer.group.name = self.name,
            messaging.message.id = event.id,
            tries,
        );
        adopt(&span, &event.trace);
        let begin = Instant::now();
        let outcome = self.apply(delivery, &event, stop).instrument(span.clone()).await;
        measure::worked();
        let result = match &outcome {
            Outcome::Done | Outcome::Known => None,
            Outcome::Failed(_) => Some("failed"),
            Outcome::Stopped => Some("stopped"),
        };
        let mut labels =
            vec![("messaging.system", self.messaging.broker.name()), ("messaging.consumer.group.name", &*self.name)];
        labels.extend(result.map(|it| ("error.type", it)));
        measure::time(&measure::EVENTS_TIME, &labels, begin.elapsed());
        match outcome {
            Outcome::Done => delivery.done().await,
            Outcome::Known => {
                tracing::debug!(parent: &span, "an event came again");
                delivery.done().await
            }
            Outcome::Stopped => delivery.again(None).await,
            Outcome::Failed(error) => {
                span.record("otel.status_code", "ERROR");
                if tries >= rules.max_deliveries {
                    return self.give_up(delivery, Some(&event), &error).instrument(span).await;
                }
                tracing::warn!(parent: &span, error, "an event failed, and will be tried again");
                delivery.again(Some(rules.pause_after(tries))).await
            }
        }
    }

    /// Runs the handler, unless it has handled this event before.
    async fn apply(&self, delivery: &dyn Delivery, event: &Event, stop: &mut Stop) -> Outcome {
        let transaction = loop {
            match self.db.begin().await {
                Ok(transaction) => break transaction,
                // It is no fault of the event, and no reason to give it up.
                Err(error) => tracing::warn!(error = %error, "an event waits for the database"),
            }
            delivery.hold().await;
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
        match tokio::time::timeout(self.messaging.rules.timeout, work).await {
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

    async fn give_up(&self, delivery: &dyn Delivery, event: Option<&Event>, reason: &str) -> Result<(), BoxError> {
        let id = event.map_or("none", |it| it.id.as_str());
        let consumer = ("messaging.consumer.group.name", self.name.clone().into());
        measure::count(&measure::EVENTS_GIVEN_UP, &[consumer]);
        if delivery.give_up(&self.name, event).await? {
            tracing::error!(consumer = self.name, id, reason, "an event was given up");
        } else {
            let what = "an event failed, and is too long to be put with those that were given up";
            tracing::error!(consumer = self.name, id, reason, "{what}");
        }
        Ok(())
    }
}
