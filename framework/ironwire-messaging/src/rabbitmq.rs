//! RabbitMQ: an exchange, and a queue for each consumer.

use crate::Messaging;
use crate::broker::{Broker, Delivery, Rules, Sent, Subscription};
use crate::event::{EVENT_ID, Event, is_word};
use futures_util::StreamExt;
use ironwire_web::settings::{invalid, optional, required};
use ironwire_web::{BoxError, Bytes};
use lapin::message::Delivery as Message;
use lapin::options::{
    BasicAckOptions, BasicConsumeOptions, BasicNackOptions, BasicPublishOptions, BasicQosOptions, ConfirmSelectOptions,
    ExchangeDeclareOptions, QueueBindOptions, QueueDeclareOptions,
};
use lapin::protocol::{AMQPErrorKind, AMQPSoftError};
use lapin::tcp::OwnedTLSConfig;
use lapin::types::{AMQPValue, FieldTable};
use lapin::uri::AMQPUri;
use lapin::{
    BasicProperties, Channel, Confirmation, Connection, ConnectionProperties, Consumer, ErrorKind, ExchangeKind,
    PublisherConfirm,
};
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::timeout;

/// How long to wait for an event before looking around.
const WAIT: Duration = Duration::from_secs(5);

/// How long RabbitMQ may take to answer.
const ANSWER: Duration = Duration::from_secs(20);

const SUBJECT: &str = "Event-Subject";
const TRIES: &str = "Event-Tries";
const CONSUMER: &str = "Event-Consumer";

/// The settings of `Messaging` with RabbitMQ.
#[derive(Clone)]
pub struct RabbitConfig {
    /// `RABBITMQ_URL`: `amqps://user:password@host:5671/vhost`, or `amqp://` without
    /// encryption. The name of a vhost is escaped: `/` is `%2f`.
    pub url: String,
    /// `RABBITMQ_CA_FILE`: certificates of your own to trust, as PEM. None.
    pub ca_file: Option<PathBuf>,
    /// `RABBITMQ_EXCHANGE`: the exchange of the events, which services that talk to each
    /// other share. The queue of a consumer has its name after it, and the events that
    /// are given up go to a queue with `_dead` after it. `events`.
    pub exchange: String,
    /// `RABBITMQ_MAX_DELIVERIES`: how often an event is tried before it is given up. 10.
    pub max_deliveries: u32,
    /// `INBOX_DAYS`: how long to remember that an event was handled. If it comes again
    /// later, it is handled again. 60 days.
    pub remember: Duration,
    /// The pause before the second try. Each next one is twice as long, up to 5
    /// minutes. 1 s.
    pub pause: Duration,
    /// `EVENT_TIMEOUT_SECONDS`: how long a handler may take for one event. 20 s.
    pub timeout: Duration,
    /// How often to look into the outbox. 200 ms.
    pub poll: Duration,
}

impl fmt::Debug for RabbitConfig {
    /// Without the URL, which can have a password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RabbitConfig")
            .field("exchange", &self.exchange)
            .field("max_deliveries", &self.max_deliveries)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl RabbitConfig {
    /// The default settings for the server at `url`.
    pub fn new(url: impl Into<String>) -> RabbitConfig {
        RabbitConfig {
            url: url.into(),
            ca_file: None,
            exchange: "events".to_string(),
            max_deliveries: 10,
            remember: Duration::from_secs(60 * 24 * 3600),
            pause: Duration::from_secs(1),
            timeout: Duration::from_secs(20),
            poll: Duration::from_millis(200),
        }
    }

    /// The settings from environment variables. `RABBITMQ_URL` has to be set. An error
    /// names the variable, and not its value.
    pub fn from_env() -> io::Result<RabbitConfig> {
        RabbitConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<RabbitConfig> {
        let default = RabbitConfig::new(required(&variable, "RABBITMQ_URL")?);
        let days = |it: u32| Duration::from_secs(u64::from(it) * 24 * 3600);
        let config = RabbitConfig {
            ca_file: optional(&variable, "RABBITMQ_CA_FILE")?,
            exchange: optional(&variable, "RABBITMQ_EXCHANGE")?.unwrap_or(default.exchange),
            max_deliveries: optional(&variable, "RABBITMQ_MAX_DELIVERIES")?.unwrap_or(default.max_deliveries),
            remember: optional(&variable, "INBOX_DAYS")?.map_or(default.remember, days),
            timeout: optional(&variable, "EVENT_TIMEOUT_SECONDS")?.map_or(default.timeout, Duration::from_secs),
            ..default
        };
        config.uri()?;
        Ok(config)
    }

    /// The address, if the settings make sense.
    fn uri(&self) -> io::Result<AMQPUri> {
        if !is_word(&self.exchange) || self.exchange.len() > 50 {
            return Err(invalid("RABBITMQ_EXCHANGE must be made of up to 50 letters, digits, _ and -"));
        }
        if self.max_deliveries == 0 || self.timeout.is_zero() || self.remember.is_zero() || self.pause.is_zero() {
            return Err(invalid("a setting of messaging is 0"));
        }
        self.url.parse().map_err(|_| invalid("RABBITMQ_URL is not valid"))
    }
}

/// A clone is the same one.
#[derive(Clone)]
struct Rabbit {
    config: Arc<RabbitConfig>,
    rules: Rules,
    uri: AMQPUri,
    trust: OwnedTLSConfig,
    open: Arc<Mutex<Open>>,
}

#[derive(Default)]
struct Open {
    connection: Option<Arc<Connection>>,
    /// The channel that sends.
    publisher: Option<Channel>,
}

impl fmt::Debug for Rabbit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.config.fmt(f)
    }
}

impl Messaging {
    /// Events through RabbitMQ (4.0 or later). If it does not answer, this goes on trying
    /// in the background, as `connect` does. An error means that a setting makes no sense.
    ///
    /// **RabbitMQ keeps an event only for the consumers that it knows**: a consumer gets
    /// what is published after its first start, even while it is away, and what nobody
    /// has ever asked for is gone. Start a new consumer before what it waits for.
    pub fn connect_rabbitmq(config: &RabbitConfig) -> Result<Messaging, BoxError> {
        let uri = config.uri()?;
        let mut trust = OwnedTLSConfig::default();
        if let Some(file) = &config.ca_file {
            let text = std::fs::read_to_string(file).map_err(|_| "cannot read RABBITMQ_CA_FILE")?;
            trust.cert_chain = Some(text);
        }
        // Two crates with a favourite each, and rustls would have none.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let RabbitConfig { max_deliveries, pause, timeout, poll, .. } = *config;
        let rules = Rules { max_deliveries, pause, timeout, poll };
        let rabbit = Rabbit { config: Arc::new(config.clone()), rules, uri, trust, open: Arc::default() };
        Ok(Messaging { broker: Arc::new(rabbit), rules })
    }
}

fn text(it: &str) -> AMQPValue {
    AMQPValue::LongString(it.into())
}

fn header<'a>(message: &'a Message, name: &str) -> Option<&'a str> {
    let value = message.properties.headers().as_ref()?.inner().get(name)?;
    std::str::from_utf8(value.as_long_string()?.as_bytes()).ok()
}

/// What a message of an event says about itself, after it was tried so often.
fn headers(event: &Event, tries: u32) -> FieldTable {
    let mut headers = FieldTable::default();
    headers.insert(EVENT_ID.into(), text(&event.id));
    headers.insert(SUBJECT.into(), text(&event.subject));
    headers.insert(TRIES.into(), AMQPValue::LongLongInt(tries.into()));
    for (name, value) in &event.trace {
        headers.insert(name.as_str().into(), text(value.to_str().unwrap_or_default()));
    }
    headers
}

/// The queue in which an event of `queue` waits for its next try. There is one for each pause,
/// and nobody looks into it: RabbitMQ moves an event back once its time is over, and has it in
/// one of the two all the time.
fn wait(queue: &str, pause: Duration) -> (String, FieldTable) {
    let pause = pause.as_millis().max(1);
    let mut more = FieldTable::default();
    more.insert("x-message-ttl".into(), AMQPValue::LongLongInt(pause as i64));
    more.insert("x-dead-letter-exchange".into(), text(""));
    more.insert("x-dead-letter-routing-key".into(), text(queue));
    more.insert("x-dead-letter-strategy".into(), text("at-least-once"));
    more.insert("x-overflow".into(), text("reject-publish"));
    (format!("{queue}.wait.{pause}"), more)
}

/// On the disk, and not only in memory.
fn stored(headers: FieldTable) -> BasicProperties {
    BasicProperties::default().with_delivery_mode(2).with_headers(headers)
}

/// Whether RabbitMQ will never take a message, since it is longer than its
/// `max_message_size`. It closes the channel then.
fn is_too_long(error: &lapin::Error) -> bool {
    let refused = AMQPErrorKind::Soft(AMQPSoftError::PRECONDITIONFAILED);
    matches!(error.kind(), ErrorKind::ProtocolError(it) if *it.kind() == refused)
}

/// Waits until RabbitMQ has stored a message. False if there is no queue for it.
async fn answer(confirm: PublisherConfirm) -> Result<bool, lapin::Error> {
    match confirm.await? {
        Confirmation::Ack(returned) => Ok(returned.is_none()),
        // A queue is full, or most of its replicas are away.
        Confirmation::Nack(_) => Err(io::Error::other("RabbitMQ cannot store an event now").into()),
        Confirmation::NotRequested => Err(io::Error::other("RabbitMQ does not confirm").into()),
    }
}

impl Rabbit {
    async fn connection(&self, open: &mut Option<Arc<Connection>>) -> Result<Arc<Connection>, BoxError> {
        if let Some(connection) = open.as_ref().filter(|it| it.status().connected()) {
            return Ok(connection.clone());
        }
        let properties = ConnectionProperties::default().with_connection_name("ironwire-messaging".into());
        let builder = lapin::ConnectionBuilder::new_with_runtime(lapin::runtime::default_runtime()?);
        let builder =
            builder.with_uri(self.uri.clone()).with_properties(properties).with_tls_config(self.trust.clone());
        let connection = timeout(ANSWER, builder.connect()).await??;
        tracing::info!("connected to RabbitMQ");
        Ok(open.insert(Arc::new(connection)).clone())
    }

    /// A channel of its own, for a consumer.
    async fn channel(&self) -> Result<Channel, BoxError> {
        let connection = self.connection(&mut self.open.lock().await.connection).await?;
        Ok(timeout(ANSWER, connection.create_channel()).await??)
    }

    /// The channel that sends, on which RabbitMQ confirms what it has stored.
    async fn publisher(&self) -> Result<Channel, BoxError> {
        let mut open = self.open.lock().await;
        if let Some(channel) = open.publisher.as_ref().filter(|it| it.status().connected()) {
            return Ok(channel.clone());
        }
        let connection = self.connection(&mut open.connection).await?;
        let work = async {
            let channel = connection.create_channel().await?;
            channel.confirm_select(ConfirmSelectOptions::default()).await?;
            self.declare_exchange(&channel).await?;
            Ok::<_, lapin::Error>(channel)
        };
        Ok(open.publisher.insert(timeout(ANSWER, work).await??).clone())
    }

    async fn declare_exchange(&self, channel: &Channel) -> Result<(), lapin::Error> {
        let options = ExchangeDeclareOptions { durable: true, ..ExchangeDeclareOptions::default() };
        channel.exchange_declare(self.exchange(), ExchangeKind::Topic, options, FieldTable::default()).await
    }

    fn exchange(&self) -> lapin::types::ShortString {
        self.config.exchange.as_str().into()
    }

    fn dead(&self) -> String {
        format!("{}_dead", self.config.exchange)
    }

    /// Declares a queue with a replica on each server of a small cluster.
    async fn declare(&self, channel: &Channel, name: &str, more: FieldTable) -> Result<(), lapin::Error> {
        let mut arguments = more;
        arguments.insert("x-queue-type".into(), text("quorum"));
        // The consumer counts: RabbitMQ would only delete an event, and tell nobody.
        arguments.insert("x-delivery-limit".into(), AMQPValue::LongLongInt(-1));
        let options = QueueDeclareOptions { durable: true, ..QueueDeclareOptions::default() };
        channel.queue_declare(name.into(), options, arguments).await.map(drop)
    }

    async fn publish(&self, channel: &Channel, event: &Event) -> Result<PublisherConfirm, lapin::Error> {
        let options = BasicPublishOptions { mandatory: true, ..BasicPublishOptions::default() };
        let (key, properties) = (event.subject.as_str().into(), stored(headers(event, 0)));
        channel.basic_publish(self.exchange(), key, options, &event.data, properties).await
    }

    /// Sends the events together. An error says nothing about any of them.
    async fn send_all(&self, channel: &Channel, events: &[Event]) -> Result<Vec<Sent>, lapin::Error> {
        let mut answers = Vec::new();
        for event in events {
            answers.push(self.publish(channel, event).await?);
        }
        let mut sent = Vec::new();
        for (confirm, event) in answers.into_iter().zip(events) {
            if !answer(confirm).await? {
                tracing::debug!(id = event.id, subject = event.subject, "no consumer has ever asked for this event");
            }
            sent.push(Sent::Stored);
        }
        Ok(sent)
    }

    /// Puts a copy into one queue, and returns once that has it.
    async fn put(
        &self,
        queue: &str,
        more: FieldTable,
        properties: BasicProperties,
        data: &[u8],
    ) -> Result<(), BoxError> {
        let channel = self.publisher().await?;
        let work = async {
            self.declare(&channel, queue, more).await?;
            let options = BasicPublishOptions { mandatory: true, ..BasicPublishOptions::default() };
            answer(channel.basic_publish("".into(), queue.into(), options, data, properties).await?).await
        };
        if timeout(ANSWER, work).await?? { Ok(()) } else { Err(format!("the queue {queue} is gone").into()) }
    }
}

#[async_trait::async_trait]
impl Broker for Rabbit {
    fn name(&self) -> &'static str {
        "rabbitmq"
    }

    async fn ready(&self) -> Result<(), BoxError> {
        self.publisher().await.map(drop)
    }

    async fn send(&self, events: &[Event]) -> (Vec<Sent>, Option<BoxError>) {
        let all = async {
            let channel = self.publisher().await?;
            Ok::<_, BoxError>(timeout(ANSWER, self.send_all(&channel, events)).await?)
        };
        match all.await {
            Ok(Ok(sent)) => return (sent, None),
            Ok(Err(error)) if is_too_long(&error) => {}
            Ok(Err(error)) => return (Vec::new(), Some(error.into())),
            Err(error) => return (Vec::new(), Some(error)),
        }
        // It does not say which one was too long, and has thrown away what came after it.
        // Consumers know those that they get again.
        let mut sent = Vec::new();
        for event in events {
            let one = async {
                let channel = self.publisher().await?;
                Ok::<_, BoxError>(timeout(ANSWER, self.send_all(&channel, std::slice::from_ref(event))).await?)
            };
            match one.await {
                Ok(Ok(_)) => sent.push(Sent::Stored),
                Ok(Err(error)) if is_too_long(&error) => sent.push(Sent::TooLong),
                Ok(Err(error)) => return (sent, Some(error.into())),
                Err(error) => return (sent, Some(error)),
            }
        }
        (sent, None)
    }

    async fn subscribe(&self, consumer: &str, subject: &str) -> Result<Box<dyn Subscription>, BoxError> {
        let queue = format!("{}.{consumer}", self.config.exchange);
        let channel = self.channel().await?;
        // One or more words are `>` for `publish`, and one and then any for RabbitMQ.
        let key = match subject.strip_suffix('>') {
            Some(start) => format!("{start}*.#"),
            None => subject.to_string(),
        };
        let work = async {
            self.declare_exchange(&channel).await?;
            self.declare(&channel, &queue, FieldTable::default()).await?;
            // Now, and not when the first event fails: a server that dies in the second after
            // it has made a queue forgets what is in it.
            self.declare(&channel, &self.dead(), FieldTable::default()).await?;
            // They double, so there are few before they stay the same.
            for tries in 1..self.rules.max_deliveries.min(20) {
                let (name, more) = wait(&queue, self.rules.pause_after(tries));
                self.declare(&channel, &name, more).await?;
            }
            let (bind, none) = (QueueBindOptions::default(), FieldTable::default());
            channel.queue_bind(queue.as_str().into(), self.exchange(), key.as_str().into(), bind, none.clone()).await?;
            // One at a time, so that the others go to other instances.
            channel.basic_qos(1, BasicQosOptions::default()).await?;
            channel.basic_consume(queue.as_str().into(), "".into(), BasicConsumeOptions::default(), none).await
        };
        let messages = timeout(ANSWER, work).await??;
        Ok(Box::new(Queue { rabbit: self.clone(), name: queue, messages, channel }))
    }

    async fn flush(&self) {}
}

/// The queue of a consumer.
struct Queue {
    rabbit: Rabbit,
    name: String,
    messages: Consumer,
    /// Closed when nobody has it any more. RabbitMQ then gives what is left to others.
    channel: Channel,
}

#[async_trait::async_trait]
impl Subscription for Queue {
    fn memory(&self) -> Option<Duration> {
        // `clean` doubles it.
        Some(self.rabbit.config.remember / 2)
    }

    async fn lag(&mut self) -> Result<u64, BoxError> {
        // It only asks: an error if there is no such queue.
        let options = QueueDeclareOptions { passive: true, durable: true, ..QueueDeclareOptions::default() };
        let queue = self.channel.queue_declare(self.name.as_str().into(), options, FieldTable::default());
        Ok(timeout(ANSWER, queue).await??.message_count().into())
    }

    async fn next(&mut self) -> Result<Option<Box<dyn Delivery>>, BoxError> {
        let Ok(next) = timeout(WAIT, self.messages.next()).await else { return Ok(None) };
        let message = next.ok_or("RabbitMQ has ended the consumer")??;
        let count = |name: &str| {
            let value = message.properties.headers().as_ref()?.inner().get(name)?;
            value.as_long_long_int().and_then(|it| u32::try_from(it).ok())
        };
        // Those that ended with a copy, those that ended with nothing, and this one.
        let tries = count(TRIES).unwrap_or(0).saturating_add(count("x-delivery-count").unwrap_or(0)).saturating_add(1);
        Ok(Some(Box::new(Delivered { rabbit: self.rabbit.clone(), queue: self.name.clone(), message, tries })))
    }
}

struct Delivered {
    rabbit: Rabbit,
    queue: String,
    message: Message,
    tries: u32,
}

#[async_trait::async_trait]
impl Delivery for Delivered {
    fn event(&self) -> Option<Event> {
        let data = Bytes::copy_from_slice(&self.message.data);
        let get = |name: &str| header(&self.message, name);
        Event::read(get(EVENT_ID)?, get(SUBJECT)?, data, get)
    }

    fn tries(&self) -> u32 {
        self.tries
    }

    /// RabbitMQ waits as long as the connection is there, up to its `consumer_timeout`.
    async fn hold(&self) {}

    async fn done(&self) -> Result<(), BoxError> {
        self.message.acker.ack(BasicAckOptions::default()).await?;
        Ok(())
    }

    /// If this ends between the copy and the end of the original, the event comes twice,
    /// and the inbox knows it.
    async fn again(&self, pause: Option<Duration>) -> Result<(), BoxError> {
        let event = self.event();
        let (Some(pause), Some(event)) = (pause, event) else {
            self.message.acker.nack(BasicNackOptions { requeue: true, ..BasicNackOptions::default() }).await?;
            return Ok(());
        };
        let (place, more) = wait(&self.queue, pause);
        self.rabbit.put(&place, more, stored(headers(&event, self.tries)), &self.message.data).await?;
        self.done().await
    }

    async fn give_up(&self, consumer: &str, event: Option<&Event>) -> Result<bool, BoxError> {
        let mut all = match event {
            Some(event) => headers(event, self.tries),
            None => self.message.properties.headers().clone().unwrap_or_default(),
        };
        all.insert(CONSUMER.into(), text(consumer));
        self.rabbit.put(&self.rabbit.dead(), FieldTable::default(), stored(all), &self.message.data).await?;
        self.done().await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables() {
        let from = |set: &[(&str, &str)]| {
            RabbitConfig::from_variables(|name| set.iter().find(|it| it.0 == name).map(|it| it.1.to_string()))
        };
        let url = ("RABBITMQ_URL", "amqps://a:hunter2@b/%2f");
        let config = from(&[url, ("INBOX_DAYS", "2")]).unwrap();
        assert_eq!((config.remember.as_secs(), config.exchange.as_str()), (172_800, "events"));
        assert!(!format!("{config:?}").contains("hunter2"));
        assert!(from(&[]).unwrap_err().to_string().contains("RABBITMQ_URL"));
        let error = from(&[("RABBITMQ_URL", "http://a:hunter2@b")]).unwrap_err().to_string();
        assert!(error.contains("RABBITMQ_URL") && !error.contains("hunter2"), "{error}");
        for bad in [("RABBITMQ_EXCHANGE", "a.b"), ("RABBITMQ_MAX_DELIVERIES", "0"), ("EVENT_TIMEOUT_SECONDS", "0")] {
            assert!(from(&[url, bad]).is_err(), "{bad:?}");
        }
    }
}
