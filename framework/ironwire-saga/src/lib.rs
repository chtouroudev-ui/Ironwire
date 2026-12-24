//! Work of several steps in several services, with an undo for each step: take something out of the stock,
//! then a payment, then the parcel. If the payment is refused, what was taken goes back.
//!
//! - A `Saga` belongs to the service that begins it. It says which steps there are, what each is asked, and
//!   what is kept of its answer. Where each saga is, is in the table `sagas`.
//! - A `Part` does one step, in the service that has the data. `act` does it, or says no; `undo` takes it back.
//!   What it has done is in the table `saga_parts` of that service.
//! - They talk through `ironwire-messaging`, whose outbox and inbox lose nothing. Whatever process is killed, the
//!   work goes on, and each `act` and each `undo` has its effect in the database once.
//! - An `undo` that goes on failing makes the saga *stuck*: an error in the log, and a metric with an alert.
//!   Then a person repairs the part and calls `Saga::again`, or does the undo by hand and says so with
//!   `undone_by_hand`, before `Saga::again`.
//!
//! **It does not isolate.** Between the steps, everybody sees what is done and may be undone: what is out of the
//! stock and not paid. Say so in the data (`reserved` and not `sold`), and undo by adding back a number, not by
//! writing an old one over it.
//!
//! UNPROVEN, like all of `framework/`.
//!
//! ```no_run
//! use ironwire_data::Database;
//! use ironwire_data::sea_orm::DatabaseTransaction;
//! use ironwire_messaging::Messaging;
//! use ironwire_saga::{Call, End, Ended, Part, Saga, start_part};
//! use ironwire_web::{AppError, BoxError};
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Serialize, Deserialize)]
//! struct Purchase { item: String, count: i32, cents: i64 }
//! #[derive(Serialize, Deserialize)]
//! struct TakeOut { item: String, count: i32 }
//! #[derive(Serialize, Deserialize)]
//! struct Taken { cents: i64 }
//!
//! /// In the service that has the stock.
//! struct Stock;
//!
//! impl Part for Stock {
//!     type Ask = TakeOut;
//!     type Answer = Taken;
//!
//!     async fn act(&self, ask: &TakeOut, _call: &Call, db: &DatabaseTransaction) -> Result<Taken, AppError> {
//!         // Any 4xx says no, and the saga undoes what came before. Any other error is tried again.
//!         if ask.count > 3 {
//!             return Err(AppError::conflict("there are only 3"));
//!         }
//!         Ok(Taken { cents: 500 })
//!     }
//!
//!     async fn undo(&self, ask: &TakeOut, taken: &Taken, _call: &Call, db: &DatabaseTransaction) -> Result<(), AppError> {
//!         Ok(())
//!     }
//! }
//!
//! struct Tell;
//!
//! impl Ended<Purchase> for Tell {
//!     async fn ended(&self, id: &str, purchase: &Purchase, end: &End, db: &DatabaseTransaction) -> Result<(), AppError> {
//!         Ok(())
//!     }
//! }
//!
//! # async fn example(messaging: Messaging, db: Database) -> Result<(), BoxError> {
//! let buy = Saga::<Purchase>::new("buy")
//!     .step("stock", |it| TakeOut { item: it.item.clone(), count: it.count }, |it, taken: Taken| it.cents = taken.cents)
//!     .step("payment", |it| it.cents, |_, ()| ())
//!     // Nothing takes a mail back, so it is the last one.
//!     .step_without_undo("mail", |it| it.item.clone(), |_, ()| ())
//!     .on_end(Tell);
//! let sagas = buy.run(&messaging, db.clone());
//! let stock = start_part(&messaging, "stock", db.clone(), Stock); // in the other service
//!
//! // In a handler: the saga begins once this is committed.
//! let transaction = db.begin().await?;
//! let id = buy.start(&transaction, &Purchase { item: "lamp".into(), count: 1, cents: 0 }).await?;
//! transaction.commit().await?;
//!
//! // Once the server has stopped:
//! stock.stop().await;
//! sagas.stop().await;
//! # Ok(())
//! # }
//! ```
//!
//! Both services need `ironwire_messaging::EventTables` and `SagaTables` in `Migrator::migrations`, and
//! `Messaging::start_relay`.

mod message;
mod migration;
mod part;
mod run;
mod saga;
mod table;

pub use migration::SagaTables;
pub use part::{Call, Part, start_part, undone_by_hand};
pub use run::{Running, State, Stuck};
pub use saga::{End, Ended, Saga};
