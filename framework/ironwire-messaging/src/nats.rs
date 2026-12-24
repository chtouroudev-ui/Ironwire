//! NATS JetStream: a stream that all consumers read, each from its own place.

use crate::broker::{Broker, Delivery, Sent, Subscription};
use crate::event::{EVENT_ID, Event};
use crate::{Messaging, MessagingConfig};
use async_nats::connection::State;
use async_nats::header::NATS_MESSAGE_ID;
use async_nats::jetstream::consumer::{AckPolicy, PullConsumer, pull};
use async_nats::jetstream::context::{PublishError, PublishErrorKind};
use async_nats::jetstream::message::PublishMessage;
use async_nats::jetstream::stream::{self, DiscardPolicy, StorageType, Stream};
use async_nats::jetstream::{self, AckKind, Context, ErrorCode, Message};
use async_nats::{ConnectOptions, HeaderMap};
use futures_util::StreamExt;
use ironwire_web::BoxError;
use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

/// How long NATS lets a request for an event wait.
const WAIT: Duration = Duration::from_secs(5);

/// When to look again at an event that cannot be put aside.
const MUCH_LATER: Duration = Duration::from_secs(3600);

/// A clone is the same one.
#[derive(Clone, Debug)]
struct Nats {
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
        let nats = Nats { nats: jetstream::new(client), config: Arc::new(config.clone()) };
        Ok(Messaging { broker: Arc::new(nats), rules: config.rules() })
    }
}

/// Whether NATS will never take this event, since it is longer than
/// `max_payload` of the server or `max_msg_size` of the stream.
fn is_too_long(error: &PublishError) -> bool {
    let of_stream = || error.source()?.downcast_ref::<jetstream::Error>().map(|it| it.error_code());
    error.kind() == PublishErrorKind::MaxPayloadExceeded
        || of_stream() == Some(ErrorCode::STREAM_MESSAGE_EXCEEDS_MAXIMUM)
}

/// The headers of a message. `unique` lets NATS know that it has it already: that is not the
/// ID for an event that was given up, since each consumer can give it up.
fn headers(event: &Event, unique: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(NATS_MESSAGE_ID, unique);
    headers.insert(EVENT_ID, event.id.as_str());
    for (name, value) in &event.trace {
        headers.insert(name.as_str(), value.to_str().unwrap_or_default());
    }
    headers
}

impl Nats {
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

#[async_trait::async_trait]
impl Broker for Nats {
    fn name(&self) -> &'static str {
        "nats"
    }

    async fn ready(&self) -> Result<(), BoxError> {
        // Else what is published now would wait in the memory of the client.
        if self.nats.client().connection_state() != State::Connected {
            return Err("there is no connection to NATS".into());
        }
        self.events().await.map(drop)
    }

    async fn send(&self, events: &[Event]) -> (Vec<Sent>, Option<BoxError>) {
        let mut answers = Vec::new();
        let mut failure = None;
        for event in events {
            let message = PublishMessage::build().payload(event.data.clone()).headers(headers(event, &event.id));
            let subject = format!("{}.{}", self.config.stream, event.subject);
            match self.nats.send_publish(subject, message).await {
                Ok(answer) => answers.push(Some(answer)),
                Err(error) if is_too_long(&error) => answers.push(None),
                Err(error) => {
                    failure = Some(error.into());
                    break;
                }
            }
        }
        let mut sent = Vec::new();
        for answer in answers {
            let Some(answer) = answer else {
                sent.push(Sent::TooLong);
                continue;
            };
            match answer.await {
                Ok(_) => sent.push(Sent::Stored),
                Err(error) if is_too_long(&error) => sent.push(Sent::TooLong),
                Err(error) => return (sent, Some(error.into())),
            }
        }
        (sent, failure)
    }

    async fn subscribe(&self, name: &str, subject: &str) -> Result<Box<dyn Subscription>, BoxError> {
        let stream = self.events().await?;
        let max_age = stream.cached_info().config.max_age;
        let consumer = pull::Config {
            durable_name: Some(name.to_string()),
            filter_subject: format!("{}.{subject}", self.config.stream),
            ack_policy: AckPolicy::Explicit,
            ack_wait: self.config.timeout + Duration::from_secs(10),
            // The consumer counts: NATS would only stop to deliver an event, and tell
            // nobody.
            max_deliver: -1,
            ..pull::Config::default()
        };
        let consumer = stream.create_consumer(consumer).await?;
        Ok(Box::new(Place { nats: self.clone(), consumer, max_age }))
    }

    async fn flush(&self) {
        let _ = self.nats.client().flush().await;
    }
}

/// The place of a consumer in the stream.
struct Place {
    nats: Nats,
    consumer: PullConsumer,
    max_age: Duration,
}

#[async_trait::async_trait]
impl Subscription for Place {
    fn memory(&self) -> Option<Duration> {
        Some(self.max_age).filter(|it| !it.is_zero())
    }

    async fn lag(&mut self) -> Result<u64, BoxError> {
        let info = self.consumer.info().await?;
        Ok(info.num_pending + info.num_ack_pending as u64)
    }

    /// Asks for one event only, since the time in which NATS wants to hear about an event
    /// begins when it is delivered, not when its turn comes.
    async fn next(&mut self) -> Result<Option<Box<dyn Delivery>>, BoxError> {
        let mut messages = self.consumer.batch().max_messages(1).expires(WAIT).messages().await?;
        let Some(message) = messages.next().await.transpose()? else { return Ok(None) };
        let tries = u32::try_from(message.info()?.delivered).unwrap_or(u32::MAX);
        Ok(Some(Box::new(Delivered { nats: self.nats.clone(), message, tries })))
    }
}

struct Delivered {
    nats: Nats,
    message: Message,
    tries: u32,
}

#[async_trait::async_trait]
impl Delivery for Delivered {
    fn event(&self) -> Option<Event> {
        let headers = self.message.headers.as_ref()?;
        let subject = self.message.subject.as_str().strip_prefix(&self.nats.config.stream)?.strip_prefix('.')?;
        let header = |name: &str| headers.get(name).map(|it| it.as_str());
        Event::read(header(EVENT_ID)?, subject, self.message.payload.clone(), header)
    }

    fn tries(&self) -> u32 {
        self.tries
    }

    async fn hold(&self) {
        let _ = self.message.ack_with(AckKind::Progress).await;
    }

    async fn done(&self) -> Result<(), BoxError> {
        self.message.ack_with(AckKind::Ack).await
    }

    async fn again(&self, pause: Option<Duration>) -> Result<(), BoxError> {
        self.message.ack_with(AckKind::Nak(pause)).await
    }

    async fn give_up(&self, consumer: &str, event: Option<&Event>) -> Result<bool, BoxError> {
        let config = &self.nats.config;
        let headers = match event {
            Some(event) => headers(event, &format!("{consumer}.{}", event.id)),
            None => self.message.headers.clone().unwrap_or_default(),
        };
        let place = self.message.subject.as_str().strip_prefix(config.stream.as_str()).unwrap_or_default();
        self.nats.dead().await?;
        let copy = PublishMessage::build().payload(self.message.payload.clone()).headers(headers);
        let subject = format!("{}.{consumer}{place}", config.dead_stream());
        let result = match self.nats.nats.send_publish(subject, copy).await {
            Ok(answer) => answer.await.map(drop),
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            if !is_too_long(&error) {
                return Err(error.into());
            }
            // The copy has longer headers. The event itself is still in its
            // stream, and must not hold up the others.
            self.again(Some(MUCH_LATER)).await?;
            return Ok(false);
        }
        self.message.ack_with(AckKind::Term).await?;
        Ok(true)
    }
}
