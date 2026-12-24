//! What carries the events. The outbox, the inbox and the tries are the same for all.

use crate::event::Event;
use ironwire_web::BoxError;
use std::fmt::Debug;
use std::time::Duration;

/// What does not depend on the broker.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Rules {
    pub max_deliveries: u32,
    pub pause: Duration,
    pub timeout: Duration,
    pub poll: Duration,
}

impl Rules {
    /// How long to wait after this many tries.
    pub fn pause_after(&self, tries: u32) -> Duration {
        self.pause.saturating_mul(1 << tries.saturating_sub(1).min(16)).min(Duration::from_secs(300))
    }
}

/// What became of an event that was sent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Sent {
    Stored,
    /// The broker will never take it.
    TooLong,
}

#[async_trait::async_trait]
pub(crate) trait Broker: Debug + Send + Sync {
    /// For traces and logs.
    fn name(&self) -> &'static str;

    /// Whether an event can be sent now. An error else.
    async fn ready(&self) -> Result<(), BoxError>;

    /// Sends the events in this order. What became of the first of them, and an error if
    /// these are not all. For the others, it is not known.
    async fn send(&self, events: &[Event]) -> (Vec<Sent>, Option<BoxError>);

    /// The events of a consumer, from where its last instance stopped.
    async fn subscribe(&self, consumer: &str, subject: &str) -> Result<Box<dyn Subscription>, BoxError>;

    /// Waits until the last answers are on their way.
    async fn flush(&self);
}

#[async_trait::async_trait]
pub(crate) trait Subscription: Send {
    /// How long an event can come again. None if there is no end to it.
    fn memory(&self) -> Option<Duration>;

    /// How many events wait for this consumer: all of them, or with Kafka those of the partitions that this
    /// instance has. RabbitMQ does not count what an instance has at work.
    async fn lag(&mut self) -> Result<u64, BoxError>;

    /// The next event. None if there is none for some time, and an error if the broker
    /// does not know this consumer any more.
    async fn next(&mut self) -> Result<Option<Box<dyn Delivery>>, BoxError>;
}

/// An event in the hands of a consumer, until one of `done`, `again` and `give_up`.
#[async_trait::async_trait]
pub(crate) trait Delivery: Send + Sync {
    /// None if it is none of `publish`.
    fn event(&self) -> Option<Event>;

    /// How often it was delivered, with this time.
    fn tries(&self) -> u32;

    /// Says that it is still being handled.
    async fn hold(&self);

    async fn done(&self) -> Result<(), BoxError>;

    /// Lets it come again: after `pause`, or at once to another instance.
    async fn again(&self, pause: Option<Duration>) -> Result<(), BoxError>;

    /// Moves it to those that failed too often. False if there is no way to; then it comes
    /// again much later.
    async fn give_up(&self, consumer: &str, event: Option<&Event>) -> Result<bool, BoxError>;
}
