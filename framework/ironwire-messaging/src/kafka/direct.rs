//! What only happens at the wrong moment, against a real Kafka: scripts/kafka.sh. The
//! consumer is driven by hand here, so that the moment comes each time.

use super::*;
use rdkafka::consumer::BaseConsumer;
use std::sync::atomic::{AtomicU32, Ordering};

const PATIENCE: Duration = Duration::from_secs(60);

fn kafka(change: impl FnOnce(&mut KafkaConfig)) -> Kafka {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let variable = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let count = COUNT.fetch_add(1, Ordering::SeqCst);
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis();
    let mut config = KafkaConfig {
        tls: false,
        user: Some("test".to_string()),
        password: Some(variable("TEST_KAFKA_PASSWORD")),
        topic: format!("direct{now}-{}-{count}", std::process::id()),
        partitions: 1,
        max_deliveries: 1,
        ..KafkaConfig::new(variable("TEST_KAFKA_BROKERS"))
    };
    change(&mut config);
    Kafka::new(&config).unwrap()
}

impl Kafka {
    /// Sends events with the names 0, 1, ... in this order.
    async fn fill(&self, subject: &str, count: usize) {
        self.ready().await.unwrap();
        let event = |it: usize| Event::read(&it.to_string(), subject, Bytes::from_static(b"1"), |_| None).unwrap();
        let events: Vec<Event> = (0..count).map(event).collect();
        let (sent, error) = self.send(&events).await;
        assert!(error.is_none() && sent.len() == count, "{error:?}");
    }

    /// Where the group `one` goes on.
    async fn place(&self, partition: i32) -> Offset {
        let mut client = self.client.clone();
        let topic = self.config.topic.clone();
        client.set("group.id", self.group("one"));
        let work = move || {
            let consumer: BaseConsumer = client.create().unwrap();
            let mut places = TopicPartitionList::new();
            places.add_partition(&topic, partition);
            consumer.committed_offsets(places, PATIENCE).unwrap().elements()[0].offset()
        };
        spawn_blocking(work).await.unwrap()
    }

    async fn delete(&self, topics: &[&str]) {
        let admin: AdminClient<Context> = self.client.create_with_context(Context::default()).unwrap();
        admin.delete_topics(topics, &AdminOptions::new()).await.unwrap();
    }

    async fn end(&self) {
        self.flush().await;
        self.delete(&[&self.config.topic, &self.dead()]).await;
    }
}

impl Partitions {
    async fn one(&mut self) -> Box<dyn Delivery> {
        let work = async {
            loop {
                if let Some(delivery) = self.next().await.unwrap() {
                    return delivery;
                }
            }
        };
        timeout(PATIENCE, work).await.expect("one more")
    }

    /// One that came before the partition was lost, or before it came back.
    fn stale(&self, message: OwnedMessage) -> Got {
        Got { message, turn: u64::MAX }
    }
}

fn id(delivery: &dyn Delivery) -> String {
    delivery.event().unwrap().id
}

async fn until(what: &str, mut is_so: impl AsyncFnMut() -> bool) {
    let start = Instant::now();
    while !is_so().await {
        assert!(start.elapsed() < PATIENCE, "not after {PATIENCE:?}: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// An instance has an event of a partition that another one has now. It must not set that
/// one back.
#[tokio::test]
#[ignore = "needs Kafka"]
async fn a_partition_moves() {
    let kafka = kafka(|it| it.partitions = 2);
    kafka.fill("a", 40).await;
    let mut first = kafka.open("one", "a").await.unwrap();
    let mut held: HashMap<String, Box<dyn Delivery>> = HashMap::new();
    let mut partitions = HashSet::new();
    while held.len() < 2 {
        let delivery = first.one().await;
        let id = id(&*delivery);
        if partitions.insert(partition_of(&kafka, &id).await) {
            held.insert(id, delivery);
        }
    }
    let mut second = kafka.open("one", "a").await.unwrap();
    let moved = {
        let mut came = std::pin::pin!(second.one());
        loop {
            tokio::select! {
                one = &mut came => break one,
                () = tokio::time::sleep(Duration::from_millis(50)) => held.values().next().unwrap().hold().await,
            }
        }
    };
    let partition = partition_of(&kafka, &id(&*moved)).await;
    // The same one: nobody has said that it is done.
    let old = held.remove(&id(&*moved)).unwrap();
    moved.done().await.unwrap();
    second.one().await.done().await.unwrap();
    until("two are done", async || kafka.place(partition).await == Offset::Offset(2)).await;
    old.done().await.unwrap();
    // What is still its own goes on.
    held.into_values().next().unwrap().done().await.unwrap();
    until("the other one is done", async || kafka.place(1 - partition).await == Offset::Offset(1)).await;
    assert_eq!(kafka.place(partition).await, Offset::Offset(2));
    drop((first, second, old, moved));
    kafka.end().await;
}

/// The partition in which the event with this name is.
async fn partition_of(kafka: &Kafka, id: &str) -> i32 {
    let (client, topic, id) = (kafka.client.clone(), kafka.config.topic.clone(), id.to_string());
    let work = move || {
        let consumer: BaseConsumer = client.clone().set("group.id", "none").create().unwrap();
        let mut places = TopicPartitionList::new();
        for partition in 0..2 {
            places.add_partition_offset(&topic, partition, Offset::Beginning).unwrap();
        }
        consumer.assign(&places).unwrap();
        loop {
            let message = consumer.poll(PATIENCE).expect("one more").unwrap();
            if message.key() == Some(id.as_bytes()) {
                return message.partition();
            }
        }
    };
    spawn_blocking(work).await.unwrap()
}

/// Kafka may still send something while it is told to wait.
#[tokio::test]
#[ignore = "needs Kafka"]
async fn held_and_nothing_lost() {
    let kafka = kafka(|_| {});
    kafka.fill("a", 100).await;
    let mut events = kafka.open("one", "a").await.unwrap();
    for number in 0..100 {
        let delivery = events.one().await;
        assert_eq!(id(&*delivery), number.to_string());
        delivery.hold().await;
        delivery.done().await.unwrap();
    }
    drop(events);
    kafka.end().await;
}

/// While the database is away for long, the events stay in Kafka and not in memory.
#[tokio::test]
#[ignore = "needs Kafka"]
async fn held_for_long() {
    let kafka = kafka(|_| {});
    kafka.fill("a", 100).await;
    let mut events = kafka.open("one", "a").await.unwrap();
    let delivery = events.one().await;
    for _ in 0..60 {
        delivery.hold().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let early = lock(&events.line.early).len();
    assert!(early < 20, "{early}");
    delivery.done().await.unwrap();
    assert_eq!(id(&*events.one().await), "1");
    drop((events, delivery));
    kafka.end().await;
}

#[tokio::test]
#[ignore = "needs Kafka"]
async fn what_is_no_longer_ours() {
    let kafka = kafka(|_| {});
    kafka.fill("a", 1).await;
    let mut events = kafka.open("one", "a").await.unwrap();
    let delivery = events.one().await;
    let message = {
        let headers = headers(&delivery.event().unwrap(), 0);
        let (topic, time) = (kafka.config.topic.clone(), rdkafka::Timestamp::now());
        OwnedMessage::new(Some(b"1".to_vec()), None, topic, time, 0, 0, Some(headers))
    };
    let stale = events.stale(message.clone());
    lock(&events.line.early).push_back(stale);
    assert!(events.next().await.unwrap().is_none());
    let stale = events.stale(message);
    events.waiting.push((SystemTime::now() + Duration::from_secs(3600), stale));
    assert!(events.next().await.unwrap().is_none());
    assert!(events.waiting.is_empty());
    drop((events, delivery));
    kafka.end().await;
}

/// Several events wait for their next try in the same topic.
#[tokio::test]
#[ignore = "needs Kafka"]
async fn they_wait_in_a_row() {
    let pause = Duration::from_millis(50);
    let kafka = kafka(|it| (it.max_deliveries, it.pause) = (2, Duration::from_millis(50)));
    kafka.fill("a", 3).await;
    let mut events = kafka.open("one", "a").await.unwrap();
    for _ in 0..3 {
        events.one().await.again(Some(pause)).await.unwrap();
    }
    for number in 0..3 {
        let delivery = events.one().await;
        assert_eq!((id(&*delivery), delivery.tries()), (number.to_string(), 2));
        delivery.done().await.unwrap();
    }
    drop(events);
    kafka.delete(&[&wait_topic(&kafka.group("one"), pause)]).await;
    kafka.end().await;
}

/// Who only skips what is for others need not read it all again next time.
#[tokio::test]
#[ignore = "needs Kafka"]
async fn many_for_others() {
    let kafka = kafka(|_| {});
    kafka.fill("b", 1200).await;
    let mut events = kafka.open("one", "a").await.unwrap();
    let work = async { while events.next().await.unwrap().is_none() {} };
    let _ = timeout(Duration::from_secs(12), work).await;
    assert_eq!(kafka.place(0).await, Offset::Offset(1000));
    drop(events);
    kafka.end().await;
}

/// It has come, and nobody has said that it is done.
#[tokio::test]
#[ignore = "needs Kafka"]
async fn only_what_is_done_is_done() {
    let kafka = kafka(|_| {});
    kafka.fill("a", 3).await;
    let mut events = kafka.open("one", "a").await.unwrap();
    assert_eq!(id(&*events.one().await), "0");
    drop(events);
    kafka.flush().await;
    // Kafka knows that it has gone, before the program ends.
    let (client, group) = (kafka.client.clone(), kafka.group("one"));
    let work = move || {
        let consumer: BaseConsumer = client.create().unwrap();
        let known = consumer.fetch_group_list(Some(&group), PATIENCE).unwrap();
        known.groups().iter().map(|it| it.members().len()).sum::<usize>()
    };
    assert_eq!(spawn_blocking(work).await.unwrap(), 0);
    let mut events = kafka.open("one", "a").await.unwrap();
    assert_eq!(id(&*events.one().await), "0");
    drop(events);
    kafka.end().await;
}

/// All of them find that the topics are not there yet.
#[tokio::test]
#[ignore = "needs Kafka"]
async fn all_begin_at_once() {
    let kafka = kafka(|_| {});
    let all = futures_util::future::join_all((0..8).map(|_| kafka.open("one", "a"))).await;
    for one in all {
        one.unwrap();
    }
    kafka.end().await;
}

/// Somebody else has made the topics.
/// Kafka says that a topic is made before each client can see it. Not each time, so many.
#[tokio::test]
#[ignore = "needs Kafka"]
async fn what_is_made_is_there() {
    let kafka = kafka(|_| {});
    let consumer: Arc<BaseConsumer> = Arc::new(kafka.client.create().unwrap());
    let mut all = Vec::new();
    for round in 0..12 {
        let names: Vec<String> = (0..2).map(|it| format!("{}-{round}-{it}", kafka.config.topic)).collect();
        let topics: Vec<_> = names.iter().map(|it| (it.clone(), 4)).collect();
        kafka.make(&topics, None).await.unwrap();
        let client = consumer.clone();
        let known = spawn_blocking(move || client.fetch_metadata(None, PATIENCE).unwrap()).await.unwrap();
        for name in &names {
            let topic = known.topics().iter().find(|it| it.name() == name).expect(name);
            assert_eq!(topic.partitions().iter().filter(|it| it.leader() >= 0).count(), 4, "{name}");
        }
        all.extend(names);
    }
    kafka.delete(&all.iter().map(String::as_str).collect::<Vec<_>>()).await;
}

/// Or Kafka would wait for it before it gives its events to another instance.
#[tokio::test]
#[ignore = "needs Kafka"]
async fn who_ends_has_left() {
    let kafka = kafka(|_| {});
    kafka.fill("a", 1).await;
    let client: Arc<BaseConsumer> = Arc::new(kafka.client.create().unwrap());
    let members = async || {
        let (client, group) = (client.clone(), kafka.group("one"));
        let work = move || {
            let list = client.fetch_group_list(Some(&group), PATIENCE).unwrap();
            list.groups().iter().map(|it| it.members().len()).sum::<usize>()
        };
        spawn_blocking(work).await.unwrap()
    };
    for _ in 0..3 {
        let mut consumer = kafka.open("one", "a").await.unwrap();
        let one = consumer.one().await;
        assert_eq!(members().await, 1);
        drop((one, consumer));
        kafka.flush().await;
        assert_eq!(members().await, 0);
    }
    // Also for one that takes longer.
    let is_over = Arc::new(AtomicU32::new(0));
    let over = is_over.clone();
    lock(&kafka.leaving).push(spawn_blocking(move || {
        std::thread::sleep(Duration::from_millis(300));
        over.store(1, Ordering::SeqCst);
    }));
    kafka.flush().await;
    assert_eq!(is_over.load(Ordering::SeqCst), 1);
    kafka.end().await;
}

#[tokio::test]
#[ignore = "needs Kafka"]
async fn no_right_to_make_topics() {
    let kafka = kafka(|_| {});
    let config = KafkaConfig { user: Some("guest".to_string()), ..(*kafka.config).clone() };
    let guest = Kafka::new(&config).unwrap();
    let error = guest.open("one", "a").await.err().expect("there is no topic").to_string();
    assert!(error.contains(&kafka.config.topic), "{error}");
    drop(kafka.open("one", "a").await.unwrap());
    guest.fill("a", 1).await;
    let mut events = guest.open("one", "a").await.unwrap();
    events.one().await.done().await.unwrap();
    drop(events);
    guest.flush().await;
    kafka.end().await;
}

/// Kafka never tells a consumer that its topic is gone.
#[tokio::test]
#[ignore = "needs Kafka"]
async fn the_topic_is_gone() {
    let kafka = kafka(|_| {});
    kafka.fill("a", 1).await;
    let mut events = kafka.open("one", "a").await.unwrap();
    events.one().await.done().await.unwrap();
    kafka.delete(&[&kafka.config.topic]).await;
    let work = async {
        loop {
            if let Err(error) = events.next().await {
                return error.to_string();
            }
        }
    };
    let error = timeout(PATIENCE, work).await.expect("an error");
    assert!(error.contains("is gone"), "{error}");
    drop(events);
    kafka.end().await;
}
