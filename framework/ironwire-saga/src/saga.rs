//! What a saga is made of.

use crate::message::{Ask, What, assert_name, is_id};
use crate::table::{execute, failed, one};
use ironwire_data::sea_orm::DatabaseTransaction;
use ironwire_messaging::publish;
use ironwire_web::AppError;
use ironwire_web::measure;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

/// How a saga has ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// Each step is done.
    Done,
    /// None is, or no longer. This is why.
    Undone(String),
}

/// What to do when a saga is over.
pub trait Ended<S>: Send + Sync + 'static {
    /// Its effect belongs in `db`: that counts once, together with the end. If this fails it is tried again. If it
    /// goes on failing, a saga that is done is undone, and one that is undone is stuck.
    fn ended(
        &self,
        id: &str,
        data: &S,
        end: &End,
        db: &DatabaseTransaction,
    ) -> impl Future<Output = Result<(), AppError>> + Send;
}

/// `Ended`, for any type.
#[async_trait::async_trait]
trait AnyEnded<S>: Send + Sync {
    async fn ended(&self, id: &str, data: &S, end: &End, db: &DatabaseTransaction) -> Result<(), AppError>;
}

#[async_trait::async_trait]
impl<S: Sync, E: Ended<S>> AnyEnded<S> for E {
    async fn ended(&self, id: &str, data: &S, end: &End, db: &DatabaseTransaction) -> Result<(), AppError> {
        Ended::ended(self, id, data, end, db).await
    }
}

type Question<S> = Box<dyn Fn(&S) -> Result<Value, AppError> + Send + Sync>;
type Keep<S> = Box<dyn Fn(&mut S, Value) -> Result<(), AppError> + Send + Sync>;

struct Step<S> {
    part: String,
    ask: Question<S>,
    keep: Keep<S>,
    can_undo: bool,
}

/// Work of several steps, one after the other. `S` is what it knows, from its start and from the answers: JSON,
/// in the table `sagas`. A clone is the same one.
///
/// Sagas that have begun go on with the steps that they began with. To change the steps, their order or what is in
/// `S`, give the new saga another name, and `run` the old one next to it until none of its kind is left.
pub struct Saga<S>(Arc<Inner<S>>);

pub(crate) struct Inner<S> {
    pub name: String,
    steps: Vec<Step<S>>,
    ended: Option<Box<dyn AnyEnded<S>>>,
    pub step_timeout: Duration,
    pub undo_timeout: Duration,
    pub undo_tries: u32,
    pub keep: Duration,
}

impl<S> Clone for Saga<S> {
    fn clone(&self) -> Saga<S> {
        Saga(self.0.clone())
    }
}

/// One that began, as its row has it. The row is locked.
pub(crate) struct Row {
    pub id: String,
    pub data: String,
    pub state: String,
    pub step: i32,
    pub tries: i32,
    pub reason: Option<String>,
}

/// Begins with `$1`. Whoever has the row lets others wait, or not (`SKIP LOCKED`).
const FIND: &str = "SELECT id, data, state, step, tries, reason, steps FROM sagas WHERE id = $1 AND name = $2";

impl<S: Serialize + DeserializeOwned + Send + Sync + 'static> Saga<S> {
    /// A saga without steps. The name has letters, digits, `_` and `-`.
    pub fn new(name: &str) -> Saga<S> {
        assert_name(name);
        Saga(Arc::new(Inner {
            name: name.to_string(),
            steps: Vec::new(),
            ended: None,
            step_timeout: Duration::from_secs(3600),
            undo_timeout: Duration::from_secs(900),
            undo_tries: 5,
            keep: Duration::from_secs(30 * 86400),
        }))
    }

    fn change(mut self, change: impl FnOnce(&mut Inner<S>)) -> Saga<S> {
        change(Arc::get_mut(&mut self.0).expect("change a saga before it is cloned"));
        self
    }

    fn add<A: Serialize, B: DeserializeOwned>(
        self,
        part: &str,
        ask: impl Fn(&S) -> A + Send + Sync + 'static,
        keep: impl Fn(&mut S, B) + Send + Sync + 'static,
        can_undo: bool,
    ) -> Saga<S> {
        assert_name(part);
        let ask = Box::new(move |data: &S| {
            serde_json::to_value(ask(data)).map_err(|_| AppError::internal("what a step is asked cannot be JSON"))
        });
        let keep = Box::new(move |data: &mut S, answer: Value| {
            // Without the error, which can have a part of the data.
            let answer = serde_json::from_value(answer);
            keep(data, answer.map_err(|_| AppError::internal("the answer of a step has another form than expected"))?);
            Ok(())
        });
        self.change(|it| it.steps.push(Step { part: part.to_string(), ask, keep, can_undo }))
    }

    /// One more step: `ask` makes what the part with this name is asked, and `keep` takes what is needed of its
    /// answer. Both run again if something fails, so they do nothing else.
    pub fn step<A: Serialize, B: DeserializeOwned>(
        self,
        part: &str,
        ask: impl Fn(&S) -> A + Send + Sync + 'static,
        keep: impl Fn(&mut S, B) + Send + Sync + 'static,
    ) -> Saga<S> {
        self.add(part, ask, keep, true)
    }

    /// One more step, which nothing takes back, such as a mail. If a later step says no, this one stays done, so
    /// put it after those that can.
    pub fn step_without_undo<A: Serialize, B: DeserializeOwned>(
        self,
        part: &str,
        ask: impl Fn(&S) -> A + Send + Sync + 'static,
        keep: impl Fn(&mut S, B) + Send + Sync + 'static,
    ) -> Saga<S> {
        self.add(part, ask, keep, false)
    }

    /// What to do when it is over.
    pub fn on_end(self, ended: impl Ended<S>) -> Saga<S> {
        self.change(|it| it.ended = Some(Box::new(ended)))
    }

    /// For how long to wait for the answer of a step (an hour). Then the saga is undone, and a part that comes back
    /// later does not do it any more.
    pub fn step_timeout(self, time: Duration) -> Saga<S> {
        self.change(|it| it.step_timeout = time)
    }

    /// For how long to wait for the answer of an undo (15 minutes) and how often to ask for it (5 times), until
    /// the saga is stuck. Each time, the part tries as often as `Messaging` says.
    pub fn undo_timeout(self, time: Duration, tries: u32) -> Saga<S> {
        assert!(tries > 0, "an undo needs a try");
        self.change(|it| (it.undo_timeout, it.undo_tries) = (time, tries))
    }

    /// For how long to keep the rows of sagas of this name that are over (30 days).
    pub fn keep(self, time: Duration) -> Saga<S> {
        self.change(|it| it.keep = time)
    }

    pub(crate) fn inner(&self) -> &Inner<S> {
        &self.0
    }

    /// The names of the steps, to tell whether a row is of this saga as it is now.
    pub(crate) fn steps(&self) -> String {
        let name = |it: &Step<S>| format!("{}{}", it.part, if it.can_undo { "" } else { "!" });
        self.0.steps.iter().map(name).collect::<Vec<_>>().join(" ")
    }

    pub(crate) fn part(&self, step: i32) -> &str {
        self.0.steps.get(step as usize).map_or("", |it| &it.part)
    }

    pub(crate) fn can_undo(&self, step: i32) -> bool {
        self.0.steps.get(step as usize).is_some_and(|it| it.can_undo)
    }

    /// Begins once the transaction is committed, and never if it is not. Returns the ID.
    pub async fn start(&self, db: &DatabaseTransaction, data: &S) -> Result<String, AppError> {
        if self.0.steps.is_empty() {
            return Err(AppError::internal("a saga without steps"));
        }
        let id = format!("{:032x}", rand::random::<u128>());
        let sql = "INSERT INTO sagas (id, name, steps, data, state, step, tries) VALUES ($1, $2, $3, $4, 'acting', 0, 0)";
        let values = [id.clone().into(), self.0.name.clone().into(), self.steps().into(), write(data)?.into()];
        execute(db, sql, values).await?;
        self.ask_to_act(db, &id, 0, data).await?;
        Ok(id)
    }

    /// Its row, locked. None if there is none, or, with `skip`, if somebody else has it.
    pub(crate) async fn find(&self, db: &DatabaseTransaction, id: &str, skip: bool) -> Result<Option<Row>, AppError> {
        if !is_id(id) {
            return Ok(None);
        }
        let sql = format!("{FIND} FOR UPDATE{}", if skip { " SKIP LOCKED" } else { "" });
        let Some(row) = one(db, &sql, [id.into(), self.0.name.clone().into()]).await? else { return Ok(None) };
        let steps: String = row.try_get("", "steps").map_err(failed)?;
        let row = Row {
            id: id.to_string(),
            data: row.try_get("", "data").map_err(failed)?,
            state: row.try_get("", "state").map_err(failed)?,
            step: row.try_get("", "step").map_err(failed)?,
            tries: row.try_get("", "tries").map_err(failed)?,
            reason: row.try_get("", "reason").map_err(failed)?,
        };
        if row.is_open() && steps != self.steps() {
            let text = "the steps of this saga are others now than when it began: run it with the old ones, and give the new ones another name";
            tracing::error!(saga = self.0.name, id, "{text}");
            return Err(AppError::internal(text));
        }
        Ok(Some(row))
    }

    async fn send(&self, db: &DatabaseTransaction, id: &str, step: i32, what: What) -> Result<(), AppError> {
        self.send_to(self.part(step).to_string(), db, id, step, what).await
    }

    async fn send_to(&self, part: String, db: &DatabaseTransaction, id: &str, step: i32, what: What) -> Result<(), AppError> {
        let subject = format!("saga.ask.{part}");
        publish(db, &subject, &Ask { from: self.0.name.clone(), saga: id.to_string(), step, part, what }).await.map(|_| ())
    }

    async fn ask_to_act(&self, db: &DatabaseTransaction, id: &str, step: i32, data: &S) -> Result<(), AppError> {
        let sql = "UPDATE sagas SET state = 'acting', step = $2, tries = 0, reason = NULL, data = $3, changed_at = clock_timestamp(),
            due_at = clock_timestamp() + make_interval(secs => $4) WHERE id = $1";
        let time = self.0.step_timeout.as_secs_f64();
        execute(db, sql, [id.into(), step.into(), write(data)?.into(), time.into()]).await?;
        self.send(db, id, step, What::Act((self.0.steps[step as usize].ask)(data)?)).await
    }

    /// A step has given its answer.
    pub(crate) async fn done(&self, db: &DatabaseTransaction, row: &Row, answer: Value) -> Result<(), AppError> {
        let mut data: S = read(&row.data)?;
        (self.0.steps[row.step as usize].keep)(&mut data, answer)?;
        if (row.step as usize) + 1 < self.0.steps.len() {
            return self.ask_to_act(db, &row.id, row.step + 1, &data).await;
        }
        self.end(db, &row.id, &data, End::Done).await
    }

    /// Asks for the undo of this step, or of the first one before it that has any.
    pub(crate) async fn undo_from(
        &self,
        db: &DatabaseTransaction,
        row: &Row,
        step: i32,
        reason: &str,
    ) -> Result<(), AppError> {
        let before = &self.0.steps[..(step + 1) as usize];
        match before.iter().rposition(|it| it.can_undo) {
            Some(step) => self.ask_to_undo(db, &row.id, step as i32, 1, reason).await,
            None => self.end(db, &row.id, &read(&row.data)?, End::Undone(reason.to_string())).await,
        }
    }

    /// Asks this step for it, also if it has no undo: it may not be done yet.
    pub(crate) async fn ask_to_undo(
        &self,
        db: &DatabaseTransaction,
        id: &str,
        step: i32,
        tries: i32,
        reason: &str,
    ) -> Result<(), AppError> {
        let sql = "UPDATE sagas SET state = 'undoing', step = $2, tries = $3, reason = $4, changed_at = clock_timestamp(),
            due_at = clock_timestamp() + make_interval(secs => $5) WHERE id = $1";
        let time = self.0.undo_timeout.as_secs_f64();
        execute(db, sql, [id.into(), step.into(), tries.into(), reason.into(), time.into()]).await?;
        let what = if self.0.steps[step as usize].can_undo { What::Undo } else { What::Cancel };
        self.send(db, id, step, what).await
    }

    /// Tells the parts of one with these steps that it is over.
    pub(crate) async fn forget(&self, db: &DatabaseTransaction, id: &str, steps: &str) -> Result<(), AppError> {
        for (step, part) in steps.split(' ').enumerate() {
            self.send_to(part.trim_end_matches('!').into(), db, id, step as i32, What::Forget).await?;
        }
        Ok(())
    }

    async fn end(&self, db: &DatabaseTransaction, id: &str, data: &S, end: End) -> Result<(), AppError> {
        let (state, reason) = match &end {
            End::Done => ("done", None),
            End::Undone(reason) => ("undone", Some(reason.clone())),
        };
        let sql = "UPDATE sagas SET state = $2, reason = $3, data = $4, due_at = NULL, changed_at = clock_timestamp() WHERE id = $1";
        execute(db, sql, [id.into(), state.into(), reason.into(), write(data)?.into()]).await?;
        if let Some(ended) = &self.0.ended {
            ended.ended(id, data, &end, db).await?;
        }
        self.forget(db, id, &self.steps()).await?;
        measure::count(&measure::SAGA_ENDED, &[("saga", self.0.name.clone().into()), ("result", state.into())]);
        Ok(())
    }
}

impl Row {
    pub fn is_open(&self) -> bool {
        matches!(&*self.state, "acting" | "undoing" | "stuck")
    }
}

fn write(data: &impl Serialize) -> Result<String, AppError> {
    serde_json::to_string(data).map_err(|_| AppError::internal("the data of a saga cannot be JSON"))
}

pub(crate) fn read<S: DeserializeOwned>(data: &str) -> Result<S, AppError> {
    let failed = |_| AppError::internal("the data of a saga has another form than expected: give the new one another name");
    serde_json::from_str(data).map_err(failed)
}
