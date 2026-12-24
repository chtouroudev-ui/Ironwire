//! Kafka: a topic, and a group of consumers for each name.
//!
//! Kafka only knows how far a group has come in each partition. So an event that fails goes
//! to a topic where it waits for its next try, and the next one can come.

use crate::Messaging;
use crate::broker::{Broker, Delivery, Rules, Sent, Subscription};
use crate::event::{EVENT_ID, Event, is_word};
use futures_util::FutureExt;
use ironwire_web::settings::{invalid, optional, required};
use ironwire_web::{BoxError, Bytes};
use rdkafka::admin::{AdminClient, AdminOptions, NewTopic, TopicReplication};
use rdkafka::client::ClientContext;
use rdkafka::config::{ClientConfig, RDKafkaLogLevel};
use rdkafka::consumer::{BaseConsumer, CommitMode, Consumer, ConsumerContext, Rebalance, StreamConsumer};
use rdkafka::error::{KafkaError, KafkaResult, RDKafkaErrorCode};
use rdkafka::message::{Header, Headers, Message, OwnedHeaders, OwnedMessage};
use rdkafka::producer::{FutureProducer, FutureRecord, Producer};
use rdkafka::{Offset, TopicPartitionList};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::timeout;

/// How long to wait for an event before looking around.
const WAIT: Duration = Duration::from_secs(5);

/// How long Kafka may take to answer.
const ANSWER: Duration = Duration::from_secs(20);

/// How long it may take to say that it is back.
const SIGN: Duration = Duration::from_secs(3);

/// When Kafka gives the partitions of an instance that it does not hear from to others.
const GONE: Duration = Duration::from_secs(10);

/// How often to ask Kafka whether it knows how far the group has come.
const CHECK: Duration = Duration::from_secs(5);

/// How often to look whether the topic is still there, if nothing comes.
const LOOK: Duration = Duration::from_secs(10);

/// After this many events for others, Kafka learns how far a consumer has come.
const SKIPPED: u32 = 500;

const SUBJECT: &str = "Event-Subject";
const TRIES: &str = "Event-Tries";
const CONSUMER: &str = "Event-Consumer";
const SOURCE: &str = "Event-Source";

/// The settings of `Messaging` with Kafka.
#[derive(Clone)]
pub struct KafkaConfig {
    /// `KAFKA_BROKERS`: `host:9093`, or several with commas between them.
    pub brokers: String,
    /// `KAFKA_TLS`: `false` sends everything as plain text. `true`.
    pub tls: bool,
    /// `KAFKA_CA_FILE`: certificates to trust in the place of those of the system, as PEM.
    pub ca_file: Option<PathBuf>,
    /// `KAFKA_USER`. None.
    pub user: Option<String>,
    /// `KAFKA_PASSWORD`.
    pub password: Option<String>,
    /// `KAFKA_SASL_MECHANISM`: `SCRAM-SHA-512`, `SCRAM-SHA-256`, or `PLAIN`, which needs TLS.
    /// `SCRAM-SHA-512`.
    pub mechanism: String,
    /// `KAFKA_TOPIC`: the topic of the events, which services that talk to each other
    /// share. The other topics have names that begin with it, and the events that are
    /// given up go to one with `_dead` after it. `events`.
    pub topic: String,
    /// `KAFKA_PARTITIONS`: how many partitions a new topic of events has. No more instances
    /// than this get events at the same time. 6.
    pub partitions: u32,
    /// `KAFKA_REPLICAS`: on how many servers a new topic is. As the server says, which is 1
    /// if nobody has changed that.
    pub replicas: Option<u16>,
    /// `KAFKA_MAX_AGE_DAYS`: how long a new topic keeps an event. A consumer that is away
    /// for longer misses it. 30 days.
    pub max_age: Duration,
    /// `KAFKA_MAX_DELIVERIES`: how often an event is tried before it is given up. 10.
    pub max_deliveries: u32,
    /// The pause before the second try. Each next one is twice as long, up to 5
    /// minutes. 1 s.
    pub pause: Duration,
    /// `EVENT_TIMEOUT_SECONDS`: how long a handler may take for one event. 20 s.
    pub timeout: Duration,
    /// How often to look into the outbox. 200 ms.
    pub poll: Duration,
}

impl fmt::Debug for KafkaConfig {
    /// Without the user and the password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KafkaConfig")
            .field("brokers", &self.brokers)
            .field("tls", &self.tls)
            .field("topic", &self.topic)
            .field("max_age", &self.max_age)
            .field("max_deliveries", &self.max_deliveries)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl KafkaConfig {
    /// The default settings for these brokers.
    pub fn new(brokers: impl Into<String>) -> KafkaConfig {
        KafkaConfig {
            brokers: brokers.into(),
            tls: true,
            ca_file: None,
            user: None,
            password: None,
            mechanism: "SCRAM-SHA-512".to_string(),
            topic: "events".to_string(),
            partitions: 6,
            replicas: None,
            max_age: Duration::from_secs(30 * 24 * 3600),
            max_deliveries: 10,
            pause: Duration::from_secs(1),
            timeout: Duration::from_secs(20),
            poll: Duration::from_millis(200),
        }
    }

    /// The settings from environment variables. `KAFKA_BROKERS` has to be set. An error
    /// names the variable, and not its value.
    pub fn from_env() -> io::Result<KafkaConfig> {
        KafkaConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<KafkaConfig> {
        let default = KafkaConfig::new(required(&variable, "KAFKA_BROKERS")?);
        let days = |it: u32| Duration::from_secs(u64::from(it) * 24 * 3600);
        let config = KafkaConfig {
            tls: optional(&variable, "KAFKA_TLS")?.unwrap_or(default.tls),
            ca_file: optional(&variable, "KAFKA_CA_FILE")?,
            user: optional(&variable, "KAFKA_USER")?,
            password: optional(&variable, "KAFKA_PASSWORD")?,
            mechanism: optional(&variable, "KAFKA_SASL_MECHANISM")?.unwrap_or(default.mechanism),
            topic: optional(&variable, "KAFKA_TOPIC")?.unwrap_or(default.topic),
            partitions: optional(&variable, "KAFKA_PARTITIONS")?.unwrap_or(default.partitions),
            replicas: optional(&variable, "KAFKA_REPLICAS")?,
            max_age: optional(&variable, "KAFKA_MAX_AGE_DAYS")?.map_or(default.max_age, days),
            max_deliveries: optional(&variable, "KAFKA_MAX_DELIVERIES")?.unwrap_or(default.max_deliveries),
            timeout: optional(&variable, "EVENT_TIMEOUT_SECONDS")?.map_or(default.timeout, Duration::from_secs),
            ..default
        };
        config.client()?;
        Ok(config)
    }

    /// What every client needs, if the settings make sense.
    fn client(&self) -> io::Result<ClientConfig> {
        if !is_word(&self.topic) || self.topic.len() > 50 {
            return Err(invalid("KAFKA_TOPIC must be made of up to 50 letters, digits, _ and -"));
        }
        if self.max_deliveries == 0 || self.timeout.is_zero() || self.max_age.is_zero() || self.replicas == Some(0) {
            return Err(invalid("a setting of messaging is 0"));
        }
        if !(1..=1000).contains(&self.partitions) {
            return Err(invalid("KAFKA_PARTITIONS must be from 1 to 1000"));
        }
        let mut client = ClientConfig::new();
        client.set("bootstrap.servers", &self.brokers).set("client.id", "ironwire-messaging");
        // One that is away for some time is asked again soon after it is back.
        client.set("reconnect.backoff.max.ms", "2000");
        let protocol = match (&self.user, &self.password) {
            (Some(user), Some(password)) => {
                match self.mechanism.as_str() {
                    "SCRAM-SHA-512" | "SCRAM-SHA-256" => {}
                    "PLAIN" if self.tls => {}
                    "PLAIN" => return Err(invalid("KAFKA_SASL_MECHANISM=PLAIN would send the password as plain text")),
                    _ => return Err(invalid("KAFKA_SASL_MECHANISM is not known")),
                }
                client.set("sasl.mechanism", &self.mechanism);
                client.set("sasl.username", user).set("sasl.password", password);
                if self.tls { "sasl_ssl" } else { "sasl_plaintext" }
            }
            (None, None) if self.tls => "ssl",
            (None, None) => "plaintext",
            _ => return Err(invalid("KAFKA_USER and KAFKA_PASSWORD need each other")),
        };
        client.set("security.protocol", protocol);
        if self.tls {
            client.set("enable.ssl.certificate.verification", "true");
            client.set("ssl.endpoint.identification.algorithm", "https");
            match &self.ca_file {
                Some(file) => client.set("ssl.ca.location", file.to_string_lossy()),
                // OpenSSL is built with the application, and does not know where they are.
                None => client.set("ssl.ca.location", "probe"),
            };
        }
        Ok(client)
    }
}

/// A clone is the same one.
#[derive(Clone)]
struct Kafka {
    config: Arc<KafkaConfig>,
    rules: Rules,
    client: ClientConfig,
    sender: Arc<tokio::sync::Mutex<Sender>>,
    /// Consumers that say goodbye, which takes a moment.
    leaving: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

#[derive(Default)]
struct Sender {
    producer: Option<FutureProducer<Context>>,
    /// Whether the topic is there, and the last events were sent.
    is_ready: bool,
}

impl fmt::Debug for Kafka {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.config.fmt(f)
    }
}

impl Messaging {
    /// Events through Kafka. If it does not answer, this goes on trying in the background,
    /// as `connect` does. An error means that a setting makes no sense.
    ///
    /// The topics are made when they are first needed, for which the user needs the right.
    /// Topics that are there already stay as they are.
    pub fn connect_kafka(config: &KafkaConfig) -> Result<Messaging, BoxError> {
        let kafka = Kafka::new(config)?;
        Ok(Messaging { rules: kafka.rules, broker: Arc::new(kafka) })
    }
}

fn lock<T>(it: &Mutex<T>) -> MutexGuard<'_, T> {
    it.lock().unwrap_or_else(PoisonError::into_inner)
}

type Place = (String, i32);

/// What this instance knows of a partition for as long as it has it.
struct Owned {
    /// Another one each time that it gets the partition.
    turn: u64,
    /// Whether it has handled something there. The instance before may have died of the first.
    has_begun: bool,
    /// How far Kafka was told that the group has come.
    told: Option<i64>,
    /// How far it said itself.
    known: Option<i64>,
}

#[derive(Default)]
struct State {
    turns: u64,
    owned: HashMap<Place, Owned>,
}

/// What Kafka tells beside the messages.
#[derive(Clone, Default)]
struct Context(Arc<Mutex<State>>);

impl Context {
    fn turn(&self, place: &Place) -> Option<u64> {
        lock(&self.0).owned.get(place).map(|it| it.turn)
    }
}

impl ClientContext for Context {
    fn log(&self, level: RDKafkaLogLevel, _: &str, text: &str) {
        tracing::debug!(?level, text, "Kafka");
    }

    fn error(&self, error: KafkaError, reason: &str) {
        tracing::debug!(error = %error, reason, "Kafka");
    }
}

impl ConsumerContext for Context {
    fn pre_rebalance(&self, _: &BaseConsumer<Self>, rebalance: &Rebalance<'_>) {
        let mut state = lock(&self.0);
        match rebalance {
            Rebalance::Assign(places) => {
                for it in places.elements() {
                    state.turns += 1;
                    let owned = Owned { turn: state.turns, has_begun: false, told: None, known: None };
                    state.owned.insert((it.topic().to_string(), it.partition()), owned);
                }
            }
            Rebalance::Revoke(places) => {
                for it in places.elements() {
                    state.owned.remove(&(it.topic().to_string(), it.partition()));
                }
            }
            Rebalance::Error(_) => state.owned.clear(),
        }
    }
}

/// The topic in which an event of `group` waits for its next try. All that is in one waits
/// for the same time, so the first is always the first that is due.
fn wait_topic(group: &str, pause: Duration) -> String {
    format!("{group}.wait.{}", pause.as_millis().max(1))
}

fn header<'a>(message: &'a OwnedMessage, name: &str) -> Option<&'a str> {
    let value = message.headers()?.iter().find(|it| it.key == name)?.value?;
    std::str::from_utf8(value).ok()
}

/// What a message of an event says about itself, after it was tried so often. It is as long
/// after any number of tries, so what Kafka has taken once is not too long the next time.
fn headers(event: &Event, tries: u32) -> OwnedHeaders {
    let tries = format!("{tries:010}");
    let mut headers = OwnedHeaders::new()
        .insert(Header { key: EVENT_ID, value: Some(&event.id) })
        .insert(Header { key: SUBJECT, value: Some(&event.subject) })
        .insert(Header { key: TRIES, value: Some(&tries) });
    for (name, value) in &event.trace {
        headers = headers.insert(Header { key: name.as_str(), value: Some(value.as_bytes()) });
    }
    headers
}

/// Whether `subject` is one of those that a consumer has asked for.
fn covers(pattern: &str, subject: &str) -> bool {
    let (mut pattern, mut subject) = (pattern.split('.'), subject.split('.'));
    loop {
        match (pattern.next(), subject.next()) {
            (None, None) => return true,
            (Some(">"), Some(_)) => return true,
            (Some(want), Some(word)) if want == "*" || want == word => {}
            _ => return false,
        }
    }
}

fn is_too_long(error: &KafkaError) -> bool {
    matches!(error.rdkafka_error_code(), Some(RDKafkaErrorCode::MessageSizeTooLarge))
}

impl Kafka {
    fn new(config: &KafkaConfig) -> Result<Kafka, BoxError> {
        let client = config.client()?;
        if let Some(file) = &config.ca_file {
            std::fs::read(file).map_err(|_| "cannot read KAFKA_CA_FILE")?;
        }
        let KafkaConfig { max_deliveries, pause, timeout, poll, .. } = *config;
        let rules = Rules { max_deliveries, pause, timeout, poll };
        let (sender, leaving) = (Arc::default(), Arc::default());
        Ok(Kafka { config: Arc::new(config.clone()), rules, client, sender, leaving })
    }

    fn group(&self, consumer: &str) -> String {
        format!("{}.{consumer}", self.config.topic)
    }

    fn dead(&self) -> String {
        format!("{}_dead", self.config.topic)
    }

    /// Makes the topics that are not there. Only that needs the right to make some.
    async fn make(&self, topics: &[(String, u32)], max_age: Option<Duration>) -> Result<(), BoxError> {
        let admin: AdminClient<Context> = self.client.create_with_context(Context::default())?;
        let work = move || {
            let known = admin.inner().fetch_metadata(None, SIGN)?;
            let names = known.topics().iter().map(|it| it.name().to_string()).collect::<HashSet<_>>();
            Ok::<_, KafkaError>((admin, names))
        };
        let (admin, known) = spawn_blocking(work).await??;
        let replicas = self.config.replicas.map_or(-1, i32::from);
        let keep = max_age.map_or("-1".to_string(), |it| it.as_millis().to_string());
        let new: Vec<_> = topics
            .iter()
            .filter(|it| !known.contains(&it.0))
            .map(|(name, partitions)| {
                let topic = NewTopic::new(name, *partitions as i32, TopicReplication::Fixed(replicas));
                topic.set("retention.ms", &keep).set("cleanup.policy", "delete")
            })
            .collect();
        let options = AdminOptions::new().request_timeout(Some(ANSWER)).operation_timeout(Some(ANSWER));
        let results = match new.is_empty() {
            true => Vec::new(),
            false => timeout(ANSWER, admin.create_topics(&new, &options)).await??,
        };
        for result in results {
            match result {
                Ok(_) | Err((_, RDKafkaErrorCode::TopicAlreadyExists)) => {}
                Err((name, code)) => return Err(format!("cannot make the topic {name}: {code}").into()),
            }
        }
        // Kafka says that they are made before it knows them: a moment, or seconds on a slow disk.
        let made: Vec<String> = new.iter().map(|it| it.name.to_string()).collect();
        let work = move || {
            let start = Instant::now();
            while start.elapsed() < ANSWER {
                let known = admin.inner().fetch_metadata(None, SIGN)?;
                let is_there = |name: &String| {
                    let topic = known.topics().iter().find(|it| it.name() == name);
                    topic.is_some_and(|it| {
                        !it.partitions().is_empty() && it.partitions().iter().all(|it| it.leader() >= 0)
                    })
                };
                if made.iter().all(is_there) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok::<_, KafkaError>(())
        };
        Ok(spawn_blocking(work).await??)
    }

    async fn producer(&self) -> KafkaResult<FutureProducer<Context>> {
        let mut sender = self.sender.lock().await;
        // After some errors, one never sends anything again.
        if let Some(producer) = sender.producer.as_ref().filter(|it| it.client().fatal_error().is_none()) {
            return Ok(producer.clone());
        }
        let mut client = self.client.clone();
        // Idempotent: what it sends again is there once, and all replicas in sync have it.
        client.set("enable.idempotence", "true").set("acks", "all");
        client.set("message.timeout.ms", ANSWER.as_millis().to_string());
        client.set("message.max.bytes", "1048576").set("linger.ms", "2");
        let producer: FutureProducer<Context> = client.create_with_context(Context::default())?;
        Ok(sender.producer.insert(producer).clone())
    }

    /// Returns once Kafka has it.
    async fn put(&self, topic: &str, key: &str, headers: OwnedHeaders, data: &[u8]) -> Result<(), KafkaError> {
        let producer = self.producer().await?;
        let record = FutureRecord::to(topic).key(key).payload(data).headers(headers);
        producer.send(record, ANSWER).await.map(drop).map_err(|it| it.0)
    }

    async fn put_event(&self, event: &Event) -> Result<(), KafkaError> {
        self.put(&self.config.topic, &event.id, headers(event, 0), &event.data).await
    }
}

#[async_trait::async_trait]
impl Broker for Kafka {
    fn name(&self) -> &'static str {
        "kafka"
    }

    async fn ready(&self) -> Result<(), BoxError> {
        if self.sender.lock().await.is_ready {
            return Ok(());
        }
        // Without this, a client only says after a long time that it cannot send.
        self.make(&[(self.config.topic.clone(), self.config.partitions)], Some(self.config.max_age)).await?;
        self.sender.lock().await.is_ready = true;
        Ok(())
    }

    async fn send(&self, events: &[Event]) -> (Vec<Sent>, Option<BoxError>) {
        let results = futures_util::future::join_all(events.iter().map(|it| self.put_event(it))).await;
        let mut sent = Vec::new();
        for (result, event) in results.into_iter().zip(events) {
            // It may only have been together with one that is too long.
            let result = match result {
                Err(error) if is_too_long(&error) => self.put_event(event).await,
                other => other,
            };
            match result {
                Ok(()) => sent.push(Sent::Stored),
                Err(error) if is_too_long(&error) => sent.push(Sent::TooLong),
                Err(error) => {
                    self.sender.lock().await.is_ready = false;
                    return (sent, Some(error.into()));
                }
            }
        }
        (sent, None)
    }

    async fn subscribe(&self, consumer: &str, subject: &str) -> Result<Box<dyn Subscription>, BoxError> {
        Ok(Box::new(self.open(consumer, subject).await?))
    }

    /// Waits until the consumers that have ended have told Kafka so.
    async fn flush(&self) {
        let leaving = std::mem::take(&mut *lock(&self.leaving));
        for one in leaving {
            let _ = one.await;
        }
    }
}

impl Kafka {
    async fn open(&self, consumer: &str, subject: &str) -> Result<Partitions, BoxError> {
        let group = self.group(consumer);
        let mut waits = HashMap::new();
        for tries in 1..self.rules.max_deliveries.min(20) {
            let pause = self.rules.pause_after(tries);
            waits.insert(wait_topic(&group, pause), pause);
        }
        let mut topics = vec![(self.config.topic.clone(), self.config.partitions)];
        topics.extend(waits.keys().map(|it| (it.clone(), 1)));
        self.make(&topics, Some(self.config.max_age)).await?;
        self.make(&[(self.dead(), 1)], None).await?;

        let mut client = self.client.clone();
        client.set("group.id", &group).set("partition.assignment.strategy", "cooperative-sticky");
        // Only this module says how far it has come. A new consumer begins with the oldest event.
        client.set("enable.auto.commit", "false").set("auto.offset.reset", "earliest");
        // An instance that hangs for this long loses its partitions.
        let longest = (self.rules.timeout * 2).max(Duration::from_secs(300));
        client.set("max.poll.interval.ms", longest.as_millis().min(86_400_000).to_string());
        // One that is gone without a word, as after a crash or when Kafka itself was away, is
        // waited for this long.
        client.set("session.timeout.ms", GONE.as_millis().to_string());
        client.set("queued.max.messages.kbytes", "8192");
        let context = Context::default();
        let stream: StreamConsumer<Context> = client.create_with_context(context.clone())?;
        let names: Vec<&str> = topics.iter().map(|it| it.0.as_str()).collect();
        stream.subscribe(&names)?;
        let line = Line {
            kafka: self.clone(),
            group,
            context,
            stream: Some(Arc::new(stream)),
            early: Mutex::default(),
            paused: Mutex::default(),
        };
        let (pattern, max_age) = (subject.to_string(), self.config.max_age);
        let (line, now) = (Arc::new(line), Instant::now());
        Ok(Partitions { line, pattern, max_age, waits, waiting: Vec::new(), skipped: 0, checked: now, looked: now })
    }
}

/// A message, and the turn of its partition in which it came.
struct Got {
    message: OwnedMessage,
    turn: u64,
}

impl Got {
    fn place(&self) -> Place {
        (self.message.topic().to_string(), self.message.partition())
    }
}

/// The connection of one consumer.
struct Line {
    kafka: Kafka,
    group: String,
    context: Context,
    /// Always there, until the end.
    stream: Option<Arc<StreamConsumer<Context>>>,
    /// What came while an event was held.
    early: Mutex<VecDeque<Got>>,
    /// What was told to wait while an event was held.
    paused: Mutex<Option<TopicPartitionList>>,
}

impl Drop for Line {
    /// Leaving a group can take a moment, in which this thread has better things to do.
    fn drop(&mut self) {
        let stream = self.stream.take();
        if tokio::runtime::Handle::try_current().is_ok() {
            let goodbye = spawn_blocking(move || drop(stream));
            let mut leaving = lock(&self.kafka.leaving);
            leaving.retain(|it| !it.is_finished());
            leaving.push(goodbye);
        }
    }
}

impl Line {
    fn stream(&self) -> &Arc<StreamConsumer<Context>> {
        self.stream.as_ref().expect("only taken at the end")
    }

    /// None if the partition is no longer ours.
    fn got(&self, message: OwnedMessage) -> Option<Got> {
        let turn = self.context.turn(&(message.topic().to_string(), message.partition()))?;
        Some(Got { message, turn })
    }

    /// Whether the partition has been ours ever since. If not, it comes again, here or
    /// elsewhere.
    fn is_ours(&self, got: &Got) -> bool {
        self.context.turn(&got.place()) == Some(got.turn)
    }

    /// Tells Kafka that the group goes on at `offset`, with a note for whoever does.
    fn commit(&self, got: &Got, offset: i64, note: &str, mode: CommitMode) -> KafkaResult<()> {
        // It is somebody else's business now, and would set them back.
        if !self.is_ours(got) {
            return Ok(());
        }
        if note.is_empty()
            && let Some(owned) = lock(&self.context.0).owned.get_mut(&got.place())
        {
            owned.told = Some(offset);
        }
        let mut places = TopicPartitionList::with_capacity(1);
        {
            let mut place = places.add_partition(got.message.topic(), got.message.partition());
            place.set_offset(Offset::Offset(offset))?;
            place.set_metadata(note);
        }
        self.stream().commit(&places, mode)
    }

    /// Tells Kafka again how far the group has come, if it does not know. While instances come
    /// and go it can forget what it was told, and the client never says so. Without this,
    /// whoever comes next could get many events again, which the inbox knows.
    async fn check(self: &Arc<Self>) -> Result<(), BoxError> {
        let mut places = TopicPartitionList::new();
        for ((topic, partition), owned) in &lock(&self.context.0).owned {
            if owned.told != owned.known {
                places.add_partition(topic, *partition);
            }
        }
        if places.count() == 0 {
            return Ok(());
        }
        let line = self.clone();
        // Without an answer, the next time will do.
        let known = spawn_blocking(move || line.stream().committed_offsets(places, SIGN)).await?;
        let Ok(known) = known else { return Ok(()) };
        // Nobody else gets a partition of ours meanwhile: only `recv` gives them away.
        let mut behind = TopicPartitionList::new();
        {
            let mut state = lock(&self.context.0);
            for it in known.elements() {
                let Some(owned) = state.owned.get_mut(&(it.topic().to_string(), it.partition())) else { continue };
                let Some(told) = owned.told else { continue };
                if it.offset() == Offset::Offset(told) {
                    owned.known = Some(told);
                } else {
                    behind.add_partition_offset(it.topic(), it.partition(), Offset::Offset(told))?;
                }
            }
        }
        if behind.count() > 0 {
            tracing::debug!(partitions = behind.count(), "Kafka did not know how far a consumer has come");
            self.stream().commit(&behind, CommitMode::Async)?;
        }
        Ok(())
    }

    /// How far its partitions are ahead of what the group has told Kafka, of any subject.
    async fn lag(self: &Arc<Self>) -> Result<u64, BoxError> {
        let mut places = TopicPartitionList::new();
        for (topic, partition) in lock(&self.context.0).owned.keys() {
            places.add_partition(topic, *partition);
        }
        let line = self.clone();
        let work = move || {
            let mut lag = 0;
            for it in line.stream().committed_offsets(places, SIGN)?.elements() {
                let (first, next) = line.stream().fetch_watermarks(it.topic(), it.partition(), SIGN)?;
                // One that the group has never told begins with the first.
                let place = if let Offset::Offset(place) = it.offset() { place.max(first) } else { first };
                lag += u64::try_from(next - place).unwrap_or(0);
            }
            Ok::<_, BoxError>(lag)
        };
        spawn_blocking(work).await?
    }

    /// An error if the topic is gone, of which Kafka says nothing. Then all begins again.
    async fn look(self: &Arc<Self>) -> Result<(), BoxError> {
        let line = self.clone();
        let work = move || {
            let topic = &line.kafka.config.topic;
            // Without an answer, it may still be there.
            let Ok(known) = line.stream().fetch_metadata(Some(topic), SIGN) else { return false };
            known.topics().iter().all(|it| it.partitions().is_empty())
        };
        if spawn_blocking(work).await? { Err("the topic of the events is gone".into()) } else { Ok(()) }
    }

    /// How often somebody has begun with this event and died. Only asks Kafka, and tells it
    /// that there is one more, for the first event of a partition: only that one can have
    /// killed the instance before.
    async fn deaths(self: &Arc<Self>, got: &Arc<Got>) -> Result<u32, BoxError> {
        {
            let mut state = lock(&self.context.0);
            match state.owned.get_mut(&got.place()) {
                Some(owned) if !owned.has_begun => owned.has_begun = true,
                _ => return Ok(0),
            }
        }
        let (line, got) = (self.clone(), got.clone());
        spawn_blocking(move || {
            let mut places = TopicPartitionList::with_capacity(1);
            places.add_partition(got.message.topic(), got.message.partition());
            let known = line.stream().committed_offsets(places, ANSWER)?;
            let offset = got.message.offset();
            let deaths = known.elements().first().and_then(|it| note(it.metadata(), offset)).unwrap_or(0);
            line.commit(&got, offset, &format!("{offset}:{}", deaths.saturating_add(1)), CommitMode::Sync)?;
            Ok(deaths)
        })
        .await?
    }
}

/// The number in a note about the event at `offset`.
fn note(text: &str, offset: i64) -> Option<u32> {
    let (place, count) = text.split_once(':')?;
    (place.parse() == Ok(offset)).then(|| count.parse().ok())?
}

/// What a consumer gets.
struct Partitions {
    line: Arc<Line>,
    pattern: String,
    max_age: Duration,
    /// The topics for the next tries.
    waits: HashMap<String, Duration>,
    /// The first of each of them, and when it is due.
    waiting: Vec<(SystemTime, Got)>,
    skipped: u32,
    checked: Instant,
    /// When something came, or somebody looked for the topic.
    looked: Instant,
}

impl Partitions {
    /// The first that is due, or how long until then.
    fn due(&mut self) -> Result<Got, Duration> {
        let line = &self.line;
        self.waiting.retain(|it| line.is_ours(&it.1));
        let first = self.waiting.iter().enumerate().min_by_key(|it| it.1.0).map(|it| (it.0, it.1.0));
        let Some((index, due)) = first else { return Err(WAIT) };
        match due.duration_since(SystemTime::now()) {
            // A clock that was set back does not make it wait for longer.
            Ok(left) if !left.is_zero() => Err(left.min(WAIT)),
            _ => Ok(self.waiting.swap_remove(index).1),
        }
    }

    fn pause(&self, got: &Got, is_paused: bool) -> KafkaResult<()> {
        let mut places = TopicPartitionList::with_capacity(1);
        places.add_partition(got.message.topic(), got.message.partition());
        let stream = self.line.stream();
        if is_paused { stream.pause(&places) } else { stream.resume(&places) }
    }

    /// The next one that came, whoever it is for.
    async fn come(&mut self) -> Result<Option<Got>, BoxError> {
        if self.checked.elapsed() > CHECK {
            self.line.check().await?;
            self.checked = Instant::now();
        }
        if let Some(places) = lock(&self.line.paused).take() {
            // Some may be somebody else's now.
            let _ = self.line.stream().resume(&places);
            for (_, got) in &self.waiting {
                self.pause(got, true)?;
            }
        }
        if let Some(got) = lock(&self.line.early).pop_front() {
            return Ok(Some(got));
        }
        let left = match self.due() {
            Ok(got) => {
                self.pause(&got, false)?;
                return Ok(Some(got));
            }
            Err(left) => left,
        };
        let Ok(next) = timeout(left, self.line.stream().recv()).await else {
            if self.looked.elapsed() > LOOK {
                self.line.look().await?;
                self.looked = Instant::now();
            }
            return Ok(None);
        };
        self.looked = Instant::now();
        // After an error all begins again with a new client: one that has lost the server can
        // stay outside of its group for good.
        let Some(got) = self.line.got(next?.detach()) else { return Ok(None) };
        let Some(pause) = self.waits.get(got.message.topic()) else { return Ok(Some(got)) };
        let since = got.message.timestamp().to_millis().unwrap_or(0).max(0) as u64;
        // Nothing waits for longer than this, whatever the clock of the sender said.
        let latest = SystemTime::now() + *pause;
        let due = (SystemTime::UNIX_EPOCH + Duration::from_millis(since) + *pause).min(latest);
        self.pause(&got, true)?;
        self.waiting.push((due, got));
        Ok(None)
    }
}

#[async_trait::async_trait]
impl Subscription for Partitions {
    fn memory(&self) -> Option<Duration> {
        // `clean` doubles it: an event that waits for its next try begins a new life.
        Some(self.max_age)
    }

    async fn lag(&mut self) -> Result<u64, BoxError> {
        self.line.lag().await
    }

    async fn next(&mut self) -> Result<Option<Box<dyn Delivery>>, BoxError> {
        let Some(got) = self.come().await? else { return Ok(None) };
        if !self.line.is_ours(&got) {
            return Ok(None);
        }
        // Kafka gives everything to everybody.
        if header(&got.message, SUBJECT).is_some_and(|it| !covers(&self.pattern, it)) {
            self.skipped += 1;
            if self.skipped >= SKIPPED {
                self.skipped = 0;
                self.line.commit(&got, got.message.offset() + 1, "", CommitMode::Async)?;
            }
            return Ok(None);
        }
        let got = Arc::new(got);
        let deaths = self.line.deaths(&got).await?;
        let before = header(&got.message, TRIES).and_then(|it| it.parse::<u32>().ok()).unwrap_or(0);
        let tries = before.saturating_add(deaths).saturating_add(1);
        Ok(Some(Box::new(Delivered { line: self.line.clone(), got, tries })))
    }
}

struct Delivered {
    line: Arc<Line>,
    got: Arc<Got>,
    tries: u32,
}

impl Delivered {
    fn data(&self) -> &[u8] {
        self.got.message.payload().unwrap_or_default()
    }
}

#[async_trait::async_trait]
impl Delivery for Delivered {
    fn event(&self) -> Option<Event> {
        let get = |name: &str| header(&self.got.message, name);
        Event::read(get(EVENT_ID)?, get(SUBJECT)?, Bytes::copy_from_slice(self.data()), get)
    }

    fn tries(&self) -> u32 {
        self.tries
    }

    /// Kafka wants to be asked for more, or thinks that nobody is there. So nothing more may
    /// come meanwhile.
    async fn hold(&self) {
        let stream = self.line.stream();
        if let Ok(places) = stream.assignment()
            && stream.pause(&places).is_ok()
        {
            let mut paused = lock(&self.line.paused);
            paused.get_or_insert(places);
        }
        if let Some(Ok(message)) = stream.recv().now_or_never()
            && let Some(got) = self.line.got(message.detach())
        {
            lock(&self.line.early).push_back(got);
        }
    }

    async fn done(&self) -> Result<(), BoxError> {
        Ok(self.line.commit(&self.got, self.got.message.offset() + 1, "", CommitMode::Async)?)
    }

    /// If this ends between the copy and the end of the original, the event comes twice,
    /// and the inbox knows it.
    async fn again(&self, pause: Option<Duration>) -> Result<(), BoxError> {
        let (Some(pause), Some(event)) = (pause, self.event()) else {
            // It is still where the group goes on, and nobody has died of it.
            let offset = self.got.message.offset();
            return Ok(self.line.commit(&self.got, offset, "", CommitMode::Async)?);
        };
        let topic = wait_topic(&self.line.group, pause);
        self.line.kafka.put(&topic, &event.id, headers(&event, self.tries), self.data()).await?;
        self.done().await
    }

    async fn give_up(&self, consumer: &str, event: Option<&Event>) -> Result<bool, BoxError> {
        let message = &self.got.message;
        let source = format!("{}/{}/{}", message.topic(), message.partition(), message.offset());
        let mut all = match event {
            Some(event) => headers(event, self.tries),
            None => message.headers().cloned().unwrap_or_default(),
        };
        all = all.insert(Header { key: CONSUMER, value: Some(consumer) });
        all = all.insert(Header { key: SOURCE, value: Some(&source) });
        let (kafka, dead) = (&self.line.kafka, self.line.kafka.dead());
        let key = event.map_or("", |it| &it.id);
        let result = kafka.put(&dead, key, all.clone(), self.data()).await;
        match result {
            // It says where the rest is.
            Err(error) if is_too_long(&error) => kafka.put(&dead, key, all, b"").await?,
            other => other?,
        }
        self.done().await?;
        Ok(true)
    }
}

#[cfg(test)]
mod direct;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables() {
        let from = |set: &[(&str, &str)]| {
            KafkaConfig::from_variables(|name| set.iter().find(|it| it.0 == name).map(|it| it.1.to_string()))
        };
        let brokers = ("KAFKA_BROKERS", "a:1,b:2");
        let (user, password) = (("KAFKA_USER", "ada"), ("KAFKA_PASSWORD", "hunter2"));
        let plain = ("KAFKA_SASL_MECHANISM", "PLAIN");
        let config = from(&[brokers]).unwrap();
        assert_eq!(config.client().unwrap().get("security.protocol"), Some("ssl"));
        let config = from(&[brokers, user, password, ("KAFKA_MAX_AGE_DAYS", "2")]).unwrap();
        assert_eq!((config.max_age.as_secs(), config.topic.as_str()), (172_800, "events"));
        let client = config.client().unwrap();
        assert_eq!(client.get("security.protocol"), Some("sasl_ssl"));
        assert_eq!(client.get("ssl.endpoint.identification.algorithm"), Some("https"));
        assert!(!format!("{config:?}").contains("hunter2"));
        assert!(from(&[]).unwrap_err().to_string().contains("KAFKA_BROKERS"));
        assert!(from(&[brokers, user, password, plain]).is_ok());
        let refused: [&[(&str, &str)]; 8] = [
            &[user],
            &[password],
            &[user, password, ("KAFKA_SASL_MECHANISM", "NONE")],
            &[user, password, plain, ("KAFKA_TLS", "false")],
            &[("KAFKA_TOPIC", "a.b")],
            &[("KAFKA_PARTITIONS", "0")],
            &[("KAFKA_REPLICAS", "0")],
            &[("EVENT_TIMEOUT_SECONDS", "0")],
        ];
        for bad in refused {
            let error = from(&[&[brokers], bad].concat()).unwrap_err().to_string();
            assert!(!error.contains("hunter2"), "{error}");
        }
    }

    #[test]
    fn subjects() {
        for (pattern, subject, is_one) in [
            ("a", "a", true),
            ("a", "b", false),
            ("a", "a.b", false),
            ("a.b", "a", false),
            ("a.*", "a.b", true),
            ("a.*", "a", false),
            ("a.*", "a.b.c", false),
            ("*.b", "a.b", true),
            ("a.>", "a", false),
            ("a.>", "a.b.c", true),
            (">", "a", true),
        ] {
            assert_eq!(covers(pattern, subject), is_one, "{pattern} {subject}");
        }
    }

    #[test]
    fn notes() {
        assert_eq!(note("7:2", 7), Some(2));
        for other in ["", "7", "8:2", "7:x", ":"] {
            assert_eq!(note(other, 7), None, "{other}");
        }
    }
}
