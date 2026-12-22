//! From a transaction to NATS.

use crate::background::Stop;
use crate::event::{Event, is_word};
use crate::{Messaging, PAUSE};
use async_nats::connection::State;
use async_nats::jetstream::ErrorCode;
use async_nats::jetstream::context::{PublishError, PublishErrorKind};
use async_nats::jetstream::message::PublishMessage;
use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, Statement};
use ironwire_data::{DataError, Database, sqlx};
use ironwire_web::trace::inject;
use ironwire_web::{AppError, BoxError, HeaderMap, HeaderName, HeaderValue};
use serde::Serialize;
use std::error::Error;
use std::time::{Duration, Instant};
use tracing::Instrument;

/// NATS takes 1 MiB, with the headers, unless it is told otherwise.
const LONGEST: usize = 900 << 10;

/// Whether NATS will never take this event, since it is longer than
/// `max_payload` of the server or `max_msg_size` of the stream.
pub(crate) fn is_too_long(error: &PublishError) -> bool {
    let of_stream = || error.source()?.downcast_ref::<async_nats::jetstream::Error>().map(|it| it.error_code());
    error.kind() == PublishErrorKind::MaxPayloadExceeded
        || of_stream() == Some(ErrorCode::STREAM_MESSAGE_EXCEEDS_MAXIMUM)
}

/// How many events to send before waiting for NATS to have them.
const BATCH: i64 = 100;

/// For how long to send events once the relay is stopped.
const LAST_EVENTS: Duration = Duration::from_secs(10);

/// For how long to try that again if it fails.
const LAST_TRIES: Duration = Duration::from_secs(2);

/// The key of the lock of the instance that sends: "iw-relay" in ASCII.
const RELAYING: i64 = i64::from_be_bytes(*b"iw-relay");

/// Publishes an event once the transaction is committed, and never if it is
/// not. Returns the ID of the event.
///
/// The subject has words of letters, digits, `_` and `-`, with dots between
/// them: `orders.placed`. The data goes as JSON, of at most 900 KiB. The event is
/// part of the current trace.
pub async fn publish(db: &DatabaseTransaction, subject: &str, data: &impl Serialize) -> Result<String, AppError> {
    if subject.len() > 200 || !subject.split('.').all(is_word) {
        return Err(AppError::internal(format!("{subject:?} is no subject for an event")));
    }
    let data = serde_json::to_vec(data).map_err(|_| AppError::internal("the data of an event cannot be JSON"))?;
    if data.len() > LONGEST {
        return Err(AppError::internal("the data of an event is too long"));
    }
    let id = format!("{:032x}", rand::random::<u128>());
    let span = tracing::info_span!(
        "publish",
        otel.name = format!("publish {subject}"),
        otel.kind = "producer",
        messaging.system = "nats",
        messaging.destination.name = subject,
        messaging.message.id = id,
    );
    let mut trace = HeaderMap::new();
    inject(&span, &mut trace);
    let part = |name: &str| trace.get(name).and_then(|it| it.to_str().ok()).map(str::to_string);
    let sql = "INSERT INTO outbox (id, subject, data, traceparent, tracestate) VALUES ($1, $2, $3, $4, $5)";
    let (parent, state) = (part("traceparent"), part("tracestate"));
    let values = [id.clone().into(), subject.into(), data.into(), parent.into(), state.into()];
    let insert = Statement::from_sql_and_values(DbBackend::Postgres, sql, values);
    db.execute_raw(insert).instrument(span).await.map_err(DataError::from)?;
    Ok(id)
}

/// Sends the events in the outbox until it is stopped, then what is still there.
pub(crate) async fn relay(messaging: Messaging, db: Database, mut stop: Stop) {
    let mut is_failing = false;
    loop {
        let result = send_some(&messaging, &db).await;
        let pause = match &result {
            // There may be more.
            Ok(count) if *count == BATCH as usize => Duration::ZERO,
            Ok(_) => messaging.config.poll,
            Err(_) => PAUSE,
        };
        match result {
            Err(error) if !is_failing => {
                tracing::warn!(error = %error, "events stay in the outbox for now");
                is_failing = true;
            }
            Ok(1..) if is_failing => {
                tracing::info!("events leave the outbox again");
                is_failing = false;
            }
            _ => {}
        }
        if stop.wait_for(pause).await {
            break;
        }
    }
    // What came since the last look. The next start sends what is left if there is no
    // end to it, or if it goes on failing.
    let begin = Instant::now();
    loop {
        match send_some(&messaging, &db).await {
            Ok(0) => return,
            Ok(_) if begin.elapsed() < LAST_EVENTS => {}
            Ok(_) => return tracing::warn!("events stay in the outbox until the next start: there are too many"),
            Err(_) if begin.elapsed() < LAST_TRIES => tokio::time::sleep(LAST_TRIES / 10).await,
            Err(error) => return tracing::warn!(error = %error, "events stay in the outbox until the next start"),
        }
    }
}

type Row = (i64, String, String, Vec<u8>, Option<String>, Option<String>);

/// Sends the oldest events, and deletes those that NATS has. Returns how many.
///
/// One that is too long for NATS stays in the outbox, with a negative position:
/// nothing is lost, and the others go on. For a position, the database has no
/// way but to insert the event again.
///
/// If this ends before the events are deleted, they are sent again. NATS knows
/// their IDs for 2 minutes, and the inbox of a consumer for much longer.
async fn send_some(messaging: &Messaging, db: &Database) -> Result<usize, BoxError> {
    let mut transaction = db.pool().begin().await?;
    // The lock ends with the transaction, however that ends.
    let lock = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)").bind(RELAYING);
    let is_mine: bool = lock.fetch_one(&mut *transaction).await?;
    if !is_mine {
        return Ok(0);
    }
    let sql = "SELECT position, id, subject, data, traceparent, tracestate FROM outbox
        WHERE position > 0 ORDER BY position LIMIT $1";
    let rows: Vec<Row> = sqlx::query_as(sql).bind(BATCH).fetch_all(&mut *transaction).await?;
    if rows.is_empty() {
        return Ok(0);
    }
    // Else what is published now would wait in the memory of the client.
    if messaging.nats.client().connection_state() != State::Connected {
        return Err("there is no connection to NATS".into());
    }
    messaging.events().await?;

    let mut sent = Vec::new();
    let mut too_long = Vec::new();
    for (position, id, subject, data, parent, state) in rows {
        let mut trace = HeaderMap::new();
        for (name, value) in [("traceparent", parent), ("tracestate", state)] {
            if let Some(value) = value.and_then(|it| HeaderValue::try_from(it).ok()) {
                trace.insert(HeaderName::from_static(name), value);
            }
        }
        let event = Event { id, subject, data: data.into(), trace };
        let message = PublishMessage::build().payload(event.data.clone()).headers(event.headers(&event.id));
        let subject = format!("{}.{}", messaging.config.stream, event.subject);
        match messaging.nats.send_publish(subject, message).await {
            Ok(answer) => sent.push((position, event.id, answer)),
            Err(error) if is_too_long(&error) => too_long.push((position, event.id)),
            Err(error) => return Err(error.into()),
        }
    }
    let mut done = Vec::new();
    let mut failure = None;
    for (position, id, answer) in sent {
        match answer.await {
            Ok(_) => done.push(position),
            Err(error) if is_too_long(&error) => too_long.push((position, id)),
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    let delete = sqlx::query("DELETE FROM outbox WHERE position = ANY($1)").bind(&done);
    delete.execute(&mut *transaction).await?;
    let positions: Vec<i64> = too_long.iter().map(|it| it.0).collect();
    if !positions.is_empty() {
        let sql = "WITH aside AS (DELETE FROM outbox WHERE position = ANY($1) RETURNING *)
            INSERT INTO outbox (position, id, subject, data, traceparent, tracestate) OVERRIDING SYSTEM VALUE
            SELECT -position, id, subject, data, traceparent, tracestate FROM aside";
        sqlx::query(sql).bind(&positions).execute(&mut *transaction).await?;
    }
    transaction.commit().await?;
    for (position, id) in &too_long {
        let what = "an event is too long for NATS: it was not sent, and stays in the outbox";
        tracing::error!(id, position = -position, "{what}");
    }
    failure.map_or(Ok(done.len() + too_long.len()), |error| Err(error.into()))
}
