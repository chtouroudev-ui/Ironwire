//! The service that does a step.

use crate::message::{Answer, Ask, Said, What, assert_name, is_id};
use crate::run::Running;
use crate::table::{clean, execute, failed, one};
use ironwire_data::Database;
use ironwire_data::sea_orm::{DatabaseTransaction, TransactionTrait, Value};
use ironwire_messaging::{Background, Event, Handler, Messaging, publish};
use ironwire_web::AppError;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::time::Duration;

/// How often to delete what is old.
const CLEANING: Duration = Duration::from_secs(3600);

/// For how long to know what was done for a saga that is over. An event that asks for it could still come: the
/// brokers keep them for 30 days unless they are told otherwise.
const KEEP: Duration = Duration::from_secs(90 * 86400);

/// Which step of which saga this is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    /// The ID that `Saga::start` gave.
    pub saga: String,
    /// From 0.
    pub step: u32,
    /// Whether it is taken back.
    pub is_undo: bool,
}

impl Call {
    /// The same each time that this step is tried, and no other's: an `Idempotency-Key` for a call to a
    /// service that is not in this database. `undo` has another one than `act`, which is the same each time too: it is
    /// another request.
    pub fn key(&self) -> String {
        format!("{}-{}{}", self.saga, self.step, if self.is_undo { "-undo" } else { "" })
    }
}

/// One step of a saga. Changes belong in `db`: they count once, together with the answer. What is done anywhere
/// else, such as with a call to another service, can happen twice; send `Call::key` with it.
pub trait Part: Send + Sync + 'static {
    /// What it is asked. JSON, like the answer.
    type Ask: DeserializeOwned + Send + Sync;
    type Answer: Serialize + DeserializeOwned + Send + Sync;

    /// Does it. An error with a status of 4xx says no: what `db` has of this is undone, the saga undoes the steps
    /// before, and the detail of the error is its reason. After any other error it is tried again.
    fn act(
        &self,
        ask: &Self::Ask,
        call: &Call,
        db: &DatabaseTransaction,
    ) -> impl Future<Output = Result<Self::Answer, AppError>> + Send;

    /// Takes back what `act` did when it was asked this and gave this answer. Whatever the error, it is
    /// tried again, and in the end a person has to see to it. It is not called if `act` did nothing.
    fn undo(
        &self,
        ask: &Self::Ask,
        answer: &Self::Answer,
        call: &Call,
        db: &DatabaseTransaction,
    ) -> impl Future<Output = Result<(), AppError>> + Send {
        let _ = (ask, answer, call, db);
        async { Err(AppError::internal("this part has no `undo`: the saga needs `step_without_undo` for it")) }
    }
}

/// For a person who has done the undo of a step by hand, since the part goes on failing: the part does not do it a
/// second time then, also if it is asked by a question that still waits at the broker. Call it **in the database of the
/// part, in the same transaction as the changes** of that person, with what `Saga::stuck` says. After it is committed,
/// `Saga::again` lets the saga go on.
///
/// A 409 if there is nothing to undo, since the part has done nothing or has undone it already: then leave the
/// changes out, and call `Saga::again` alone.
///
/// It does not ask who the person is. A route for it needs a role.
pub async fn undone_by_hand(db: &DatabaseTransaction, part: &str, saga: &str, step: u32) -> Result<(), AppError> {
    let sql = "UPDATE saga_parts SET state = 'undone' WHERE saga = $1 AND step = $2 AND part = $3 AND state = 'done' AND ended_at IS NULL";
    let nothing = || AppError::conflict("there is nothing to undo: this part has not done this step, or has undone it");
    let step = i32::try_from(step).map_err(|_| nothing())?;
    if !is_id(saga) || execute(db, sql, [saga.into(), step.into(), part.into()]).await? == 0 {
        return Err(nothing());
    }
    tracing::warn!(id = saga, part, step, "a step was undone by hand");
    Ok(())
}

/// Does this step for all sagas that ask for it by this name, one at a time, until it is stopped. All
/// instances of a service share the work. To do more at the same time, start several.
///
/// # Panics
///
/// If the name is not made of letters, digits, `_` and `-`.
pub fn start_part(messaging: &Messaging, name: &str, db: Database, part: impl Part) -> Running {
    assert_name(name);
    let handler = Asked { name: name.to_string(), part };
    let name = name.to_string();
    let consumer = messaging.start_consumer(&format!("saga-{name}"), &format!("saga.ask.{name}"), db.clone(), handler);
    let cleaner = Background::start(async move |mut stop| {
        loop {
            let sql = "DELETE FROM saga_parts WHERE (saga, step, part) IN (SELECT saga, step, part FROM saga_parts
                WHERE part = $3 AND ended_at < clock_timestamp() - make_interval(secs => $1) LIMIT $2 FOR UPDATE SKIP LOCKED)";
            if let Err(error) = clean(&db, sql, KEEP, &name).await {
                tracing::warn!(%error, "cannot delete what is old from saga_parts");
            }
            if stop.wait_for(CLEANING).await {
                break;
            }
        }
    });
    Running(vec![consumer, cleaner])
}

struct Asked<P> {
    name: String,
    part: P,
}

fn json(value: &impl Serialize) -> Result<String, AppError> {
    // Without the error, which can have a part of the data.
    serde_json::to_string(value).map_err(|_| AppError::internal("this cannot be JSON"))
}

fn read<T: DeserializeOwned>(what: &str, text: &str) -> Result<T, AppError> {
    serde_json::from_str(text).map_err(|_| AppError::internal(format!("{what} has another form than this part expects")))
}

impl<P: Part> Asked<P> {
    /// That of the row of this step.
    fn key(&self, call: &Call) -> [Value; 3] {
        [call.saga.clone().into(), (call.step as i32).into(), self.name.clone().into()]
    }

    /// Does it if nobody has, and says what became of it. None if it was undone before.
    async fn act(&self, ask: String, call: &Call, db: &DatabaseTransaction) -> Result<Option<Said>, AppError> {
        // If another instance does the same step now, this waits for it.
        let sql = "INSERT INTO saga_parts (saga, step, part, state) VALUES ($1, $2, $3, 'done') ON CONFLICT DO NOTHING";
        if execute(db, sql, self.key(call)).await? == 0 {
            return self.before(call, db).await.map(|it| it.and_then(|it| it.said));
        }
        let inner = db.begin().await.map_err(failed)?;
        let (state, said, answer) = match self.part.act(&read("what is asked", &ask)?, call, &inner).await {
            Ok(answer) => {
                inner.commit().await.map_err(failed)?;
                let text = json(&answer)?;
                ("done", Said::Done(read("the answer", &text)?), text)
            }
            Err(error) if error.status().is_client_error() => {
                inner.rollback().await.map_err(failed)?;
                // It can have a text of the client, and PostgreSQL has no room for this character.
                let reason = error.detail().map_or_else(|| error.status().to_string(), |it| it.replace('\0', "\u{fffd}"));
                ("refused", Said::Refused(reason.clone()), reason)
            }
            Err(error) => return Err(error),
        };
        let [saga, step, part] = self.key(call);
        let sql = "UPDATE saga_parts SET state = $4, ask = $5, answer = $6 WHERE saga = $1 AND step = $2 AND part = $3";
        execute(db, sql, [saga, step, part, state.into(), ask.into(), answer.into()]).await?;
        Ok(Some(said))
    }

    /// What was done before. The row has to be there. None if the saga is over.
    async fn before(&self, call: &Call, db: &DatabaseTransaction) -> Result<Option<Before>, AppError> {
        let sql = "SELECT state, ask, answer, ended_at IS NOT NULL AS is_over FROM saga_parts
            WHERE saga = $1 AND step = $2 AND part = $3 FOR UPDATE";
        let row = one(db, sql, self.key(call)).await?;
        let row = row.ok_or_else(|| AppError::internal("the row of a step is gone"))?;
        if row.try_get("", "is_over").map_err(failed)? {
            return Ok(None);
        }
        let state: String = row.try_get("", "state").map_err(failed)?;
        let ask: Option<String> = row.try_get("", "ask").map_err(failed)?;
        let answer: Option<String> = row.try_get("", "answer").map_err(failed)?;
        let answer = answer.unwrap_or_default();
        let said = match &*state {
            "done" => Some(Said::Done(read("the answer", &answer)?)),
            "refused" => Some(Said::Refused(answer.clone())),
            _ => None,
        };
        Ok(Some(Before { said, ask: ask.unwrap_or_default(), answer }))
    }

    /// Takes it back if it was done, and sees to it that it is not done later.
    async fn undo(&self, can_undo: bool, call: &Call, db: &DatabaseTransaction) -> Result<Option<Said>, AppError> {
        let sql = "INSERT INTO saga_parts (saga, step, part, state) VALUES ($1, $2, $3, 'undone') ON CONFLICT DO NOTHING";
        if execute(db, sql, self.key(call)).await? == 1 {
            return Ok(Some(Said::Undone));
        }
        let Some(before) = self.before(call, db).await? else { return Ok(None) };
        match before.said {
            Some(Said::Done(answer)) if !can_undo => return Ok(Some(Said::Done(answer))),
            Some(Said::Done(_)) => {
                let (ask, answer) = (read("what was asked", &before.ask)?, read("the answer", &before.answer)?);
                self.part.undo(&ask, &answer, call, db).await?;
            }
            _ => {}
        }
        execute(db, "UPDATE saga_parts SET state = 'undone' WHERE saga = $1 AND step = $2 AND part = $3", self.key(call)).await?;
        Ok(Some(Said::Undone))
    }
}

struct Before {
    said: Option<Said>,
    ask: String,
    answer: String,
}

impl<P: Part> Handler for Asked<P> {
    async fn handle(&self, event: &Event, db: &DatabaseTransaction) -> Result<(), AppError> {
        let Ask { from, saga, step, part, what } = event.json()?;
        if part != self.name || step < 0 || !is_id(&saga) {
            // Whoever sent it is no saga of this crate, and nobody waits for an answer.
            return Err(AppError::internal(format!("{} was asked for the step of another part", self.name)));
        }
        let call = Call { saga, step: step as u32, is_undo: !matches!(what, What::Act(_)) };
        let said = match what {
            What::Act(ask) => self.act(json(&ask)?, &call, db).await?,
            What::Undo => self.undo(true, &call, db).await?,
            What::Cancel => self.undo(false, &call, db).await?,
            What::Forget => {
                // Also a step that was never done, or a question that comes after this would do it.
                let sql = "INSERT INTO saga_parts (saga, step, part, state, ended_at) VALUES ($1, $2, $3, 'undone', clock_timestamp())
                    ON CONFLICT (saga, step, part) DO UPDATE
                    SET ended_at = excluded.ended_at, ask = NULL, answer = NULL";
                execute(db, sql, self.key(&call)).await?;
                None
            }
        };
        if let Some(said) = said {
            let answer = Answer { saga: call.saga, step, part, said };
            publish(db, &format!("saga.answer.{from}"), &answer).await?;
        }
        Ok(())
    }
}
