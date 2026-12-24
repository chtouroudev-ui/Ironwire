//! Looks for what keeps growing, such as the memory of a program that leaks.
//!
//! It asks for the numbers of `ironwire_web::measure` now and then, and keeps them for a long time
//! in little room: when that is full, two slots become one, and a slot is then for twice the time.
//!
//! Something may be a leak if all of these are so:
//!
//! - It is higher in each quarter of the window than in the one before, and by enough.
//! - It has not slowed down, as what warms up does.
//! - That is not because there is more to do: only times count in which there was at least about as
//!   much to do as there is now.
//! - It was so when it was seen first, and still is when the window is three times as long, and it
//!   grows about as fast.
//!
//! So what warms up for an hour or two is told from a leak, and what needs a day for it is not: there
//! is a warning, and a word when it is over.

use ironwire_web::measure::{self, Metric, Reading, Source};
use ironwire_web::settings::{invalid, optional};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::io;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How many slots there are at most. Even.
const SLOTS: usize = 240;
/// With fewer, nothing is said: four quarters of four.
const FEWEST: usize = 16;
/// How many things are looked at, at most: an application could `watch` many.
const MOST: usize = 100;
/// How much slower the last quarter may grow than all together.
const SLOWEST: f64 = 0.6;
/// How much slower it may grow than when it was seen first.
const SLOWER: f64 = 0.85;
/// How much more there may be to do at the end than before.
const MORE_WORK: f64 = 1.25;

/// When to say that something may leak.
#[derive(Clone, Debug)]
pub struct GrowthConfig {
    /// `GROWTH_WATCH`: whether to look at all. True.
    pub is_on: bool,
    /// `GROWTH_WARM_UP_MINUTES`: how long after the start nothing counts yet. 10.
    pub warm_up: Duration,
    /// `GROWTH_WINDOW_HOURS`: how far back it looks. What grows so slowly that it stays below the
    /// limits for this long is never seen. 72.
    pub window: Duration,
    /// `GROWTH_MEMORY_MB`: growth of memory in the window that is worth a word, in MiB. 32.
    pub memory: u64,
    /// `GROWTH_COUNT`: growth of the number of tasks, connections, descriptors, threads, events that
    /// wait, or of what `watch` was given, that is worth a word. 100.
    pub count: u64,
    /// `GROWTH_REPEAT_HOURS`: when to say it again if it goes on. 12.
    pub repeat: Duration,
    /// How often to look. 15 s.
    pub interval: Duration,
}

impl Default for GrowthConfig {
    fn default() -> GrowthConfig {
        GrowthConfig {
            is_on: true,
            warm_up: Duration::from_secs(600),
            window: Duration::from_secs(72 * 3600),
            memory: 32,
            count: 100,
            repeat: Duration::from_secs(12 * 3600),
            interval: Duration::from_secs(15),
        }
    }
}

impl GrowthConfig {
    /// The settings from environment variables. An error names the variable.
    pub fn from_env() -> io::Result<GrowthConfig> {
        GrowthConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<GrowthConfig> {
        let new = GrowthConfig::default();
        let time = |name, unit: u64, value| {
            let given = optional::<u64>(&variable, name)?;
            Ok::<_, io::Error>(given.map_or(value, |it| Duration::from_secs(it.saturating_mul(unit))))
        };
        let config = GrowthConfig {
            is_on: optional(&variable, "GROWTH_WATCH")?.unwrap_or(new.is_on),
            warm_up: time("GROWTH_WARM_UP_MINUTES", 60, new.warm_up)?,
            window: time("GROWTH_WINDOW_HOURS", 3600, new.window)?,
            memory: optional(&variable, "GROWTH_MEMORY_MB")?.unwrap_or(new.memory),
            count: optional(&variable, "GROWTH_COUNT")?.unwrap_or(new.count),
            repeat: time("GROWTH_REPEAT_HOURS", 3600, new.repeat)?,
            interval: new.interval,
        };
        if config.window < Duration::from_secs(3600) {
            return Err(invalid("GROWTH_WINDOW_HOURS must be at least 1"));
        }
        Ok(config)
    }
}

/// What can grow. The order is that in which it is the likely owner of the others: a queue that
/// grows takes memory, and memory takes no queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Watched,
    Outbox,
    Lag,
    Bodies,
    Unsent,
    Upgraded,
    Connections,
    Tasks,
    Threads,
    Descriptors,
    Allocated,
    Memory,
    /// Only to explain the memory.
    Cache,
}

impl Kind {
    const ALL: [(Kind, &'static Metric); 13] = [
        (Kind::Watched, &measure::WATCHED),
        (Kind::Outbox, &measure::OUTBOX),
        (Kind::Lag, &measure::EVENTS_LAG),
        (Kind::Bodies, &measure::HTTP_BODIES),
        (Kind::Unsent, &measure::HTTP_UNSENT),
        (Kind::Upgraded, &measure::UPGRADED),
        (Kind::Connections, &measure::HTTP_CONNECTIONS),
        (Kind::Tasks, &measure::TASKS),
        (Kind::Threads, &measure::THREADS),
        (Kind::Descriptors, &measure::DESCRIPTORS),
        (Kind::Allocated, &measure::ALLOCATED),
        (Kind::Memory, &measure::MEMORY),
        (Kind::Cache, &measure::CACHE_SIZE),
    ];

    fn is_bytes(self) -> bool {
        matches!(self, Kind::Bodies | Kind::Unsent | Kind::Allocated | Kind::Memory)
    }

    fn name(self, label: &str) -> String {
        match self {
            Kind::Watched => format!("`{label}`"),
            Kind::Outbox => "events in the outbox".into(),
            Kind::Lag => format!("events that wait for `{label}`"),
            Kind::Bodies => "bodies of requests".into(),
            Kind::Unsent => "answers that nobody takes".into(),
            Kind::Upgraded => "WebSockets".into(),
            Kind::Connections => "connections".into(),
            Kind::Tasks => "tasks".into(),
            Kind::Threads => "threads".into(),
            Kind::Descriptors => "open files and sockets".into(),
            Kind::Allocated => "memory that the program holds".into(),
            Kind::Memory => "memory of the process".into(),
            Kind::Cache => format!("cache `{label}`"),
        }
    }

    /// The likely owner, and what to look at.
    fn advice(self, label: &str, has_allocator: bool) -> String {
        match self {
            Kind::Watched => format!("`{label}`, which the application watches: does anything take from it?"),
            Kind::Outbox => "events that are not sent: is the broker there, and does a relay run?".into(),
            Kind::Lag => format!("the consumer `{label}` is slower than its events come"),
            Kind::Bodies => "requests that hold their bodies: handlers that do not end".into(),
            Kind::Unsent => "clients that do not take their answers".into(),
            Kind::Upgraded => "WebSockets that nobody closes".into(),
            Kind::Connections => "connections that stay open: more clients, or some that never close".into(),
            Kind::Tasks => "tasks that never end: a `tokio::spawn` that waits for something without a time limit".into(),
            Kind::Threads => "threads that never end: a `std::thread::spawn` or a client made for each request".into(),
            Kind::Descriptors => match descriptors_are() {
                Some(what) => format!("{what} that stay open: something is kept, or a task that has it never ends"),
                None => "files or sockets that stay open".into(),
            },
            Kind::Allocated => "a map, a list, a channel or a cache without a limit: compare two heap profiles".into(),
            Kind::Memory if has_allocator => {
                "not what the Rust code holds, which does not grow as much: the C libraries, stacks, or an allocator that keeps what is free"
                    .into()
            }
            Kind::Memory | Kind::Cache => {
                "a map, a list, a channel or a cache without a limit: a heap profile (ironwire-heap) says where".into()
            }
        }
    }
}

/// What most descriptors are now.
fn descriptors_are() -> Option<&'static str> {
    let mut counts = [(0, "sockets"), (0, "pipes"), (0, "files")];
    for entry in std::fs::read_dir("/proc/self/fd").ok()?.flatten() {
        let Ok(to) = std::fs::read_link(entry.path()) else { continue };
        let to = to.to_string_lossy();
        let which = if to.starts_with("socket:") { 0 } else { 1 + usize::from(!to.starts_with("pipe:")) };
        counts[which].0 += 1;
    }
    counts.into_iter().max_by_key(|it| it.0).map(|it| it.1)
}

/// What something is called: `label` is the name of a queue, a consumer or a cache.
type Key = (Kind, Cow<'static, str>);

#[derive(Clone, Default)]
struct Slot {
    /// How much was dealt with in it.
    work: f64,
    /// The lowest of each: what comes and goes is not what stays.
    lowest: BTreeMap<Key, f64>,
}

impl Slot {
    fn with(mut self, other: &Slot) -> Slot {
        self.work += other.work;
        for (key, value) in &other.lowest {
            let lowest = self.lowest.entry(key.clone()).or_insert(*value);
            *lowest = lowest.min(*value);
        }
        self
    }
}

/// How much something has grown.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Growth {
    from: f64,
    to: f64,
    per_hour: f64,
}

/// Not grown, or not known, since there was too little time with as much to do as now.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Verdict {
    Grows(Growth),
    Stands,
    Unknown,
}

struct Window {
    /// How many looks make a slot. It doubles.
    looks: u32,
    longest: Duration,
    interval: Duration,
    slots: Vec<Slot>,
    filling: Slot,
    looked: u32,
}

impl Window {
    fn new(config: &GrowthConfig) -> Window {
        let (interval, longest) = (config.interval, config.window);
        Window { looks: 1, longest, interval, slots: Vec::new(), filling: Slot::default(), looked: 0 }
    }

    fn slot_time(&self) -> Duration {
        self.interval * self.looks
    }

    fn time(&self) -> Duration {
        self.slot_time() * self.slots.len() as u32
    }

    /// True if there is a new slot.
    fn add(&mut self, look: Slot) -> bool {
        self.filling = std::mem::take(&mut self.filling).with(&look);
        self.looked += 1;
        if self.looked < self.looks {
            return false;
        }
        self.looked = 0;
        self.slots.push(std::mem::take(&mut self.filling));
        if self.slots.len() >= SLOTS {
            if self.slot_time() * SLOTS as u32 * 2 <= self.longest * 2 && self.time() < self.longest {
                let pairs = self.slots.chunks(2);
                self.slots = pairs.map(|it| it[1..].iter().fold(it[0].clone(), Slot::with)).collect();
                self.looks *= 2;
            } else {
                self.slots.remove(0);
            }
        }
        true
    }

    fn keys(&self) -> impl Iterator<Item = &Key> {
        self.slots.last().into_iter().flat_map(|it| it.lowest.keys())
    }

    /// From the first quarter to the last, whatever was to do.
    fn rise(&self, key: &Key) -> Option<Growth> {
        let values: Vec<f64> = self.slots.iter().filter_map(|it| it.lowest.get(key).copied()).collect();
        let quarter = values.len() / 4;
        let from = median(values[..quarter].iter().copied())?;
        let to = median(values[values.len() - quarter..].iter().copied())?;
        let hours = self.slot_time().as_secs_f64() * values.len() as f64 * 0.75 / 3600.0;
        Some(Growth { from, to, per_hour: (to - from) / hours })
    }

    fn judge(&self, key: &Key, least: f64) -> Verdict {
        // From where it is known. A queue that is new has grown from nothing, but not for long.
        let first = self.slots.iter().position(|it| it.lowest.contains_key(key)).unwrap_or(self.slots.len());
        let slots = &self.slots[first..];
        if slots.len() < FEWEST {
            return Verdict::Unknown;
        }
        let quarter = |at: usize| &slots[slots.len() * at / 4..slots.len() * (at + 1) / 4];
        let work = median(quarter(3).iter().map(|it| it.work)).unwrap_or(0.0);
        // One or two more in a slot are chance.
        let enough = work / MORE_WORK - 2.0;
        let mut levels = [0.0; 4];
        for (at, level) in levels.iter_mut().enumerate() {
            let quarter = quarter(at);
            let similar = quarter.iter().filter(|it| at == 3 || it.work >= enough);
            let values: Vec<f64> = similar.filter_map(|it| it.lowest.get(key).copied()).collect();
            if values.len() < quarter.len().div_ceil(4).max(2) {
                return Verdict::Unknown;
            }
            *level = median(values.into_iter()).unwrap_or(0.0);
        }
        let grown = levels[3] - levels[0];
        let is_steady = levels.windows(2).all(|it| it[1] > it[0]) && levels[3] - levels[2] >= SLOWEST * grown / 3.0;
        if !is_steady || grown < least || grown < levels[0] / 10.0 {
            return Verdict::Stands;
        }
        // From the middle of the first quarter to the middle of the last.
        let hours = self.slot_time().as_secs_f64() * slots.len() as f64 * 0.75 / 3600.0;
        Verdict::Grows(Growth { from: levels[0], to: levels[3], per_hour: grown / hours })
    }
}

fn median(values: impl Iterator<Item = f64>) -> Option<f64> {
    let mut values: Vec<f64> = values.collect();
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied()
}

/// Something that has grown at the last look.
struct Suspect {
    growth: Growth,
    /// How fast it grew when it was seen first.
    per_hour: f64,
    /// How long the window was when it was seen first.
    since: Duration,
    seen: Instant,
    is_sure: bool,
}

/// What to say.
#[derive(Debug, PartialEq)]
pub(crate) enum Said {
    /// May be a leak: what has grown, in words, and the likely owner.
    May { growing: String, likely: String, hours: f64 },
    /// It is over.
    Over(String),
}

pub(crate) struct Watcher {
    config: GrowthConfig,
    window: Window,
    begin: Instant,
    work: u64,
    suspects: BTreeMap<Key, Suspect>,
    /// What was said last, and when.
    said: Option<(Vec<Key>, Instant)>,
    limits: BTreeMap<Cow<'static, str>, f64>,
    has_allocator: bool,
}

impl Watcher {
    pub fn new(config: GrowthConfig, now: Instant) -> Watcher {
        Watcher {
            window: Window::new(&config),
            config,
            begin: now,
            work: 0,
            suspects: BTreeMap::new(),
            said: None,
            limits: BTreeMap::new(),
            has_allocator: false,
        }
    }

    /// Takes the numbers of now, and `work`, how much was dealt with since the start.
    pub fn look(&mut self, readings: &[Reading], work: u64, now: Instant) -> Option<Said> {
        let more = work.saturating_sub(self.work);
        self.work = work;
        if now.duration_since(self.begin) < self.config.warm_up {
            return None;
        }
        let mut look = Slot { work: more as f64, lowest: BTreeMap::new() };
        for reading in readings {
            let label = reading.labels.first().map_or(Cow::Borrowed(""), |it| it.1.clone());
            if reading.metric == &measure::CACHE_LIMIT {
                self.limits.insert(label, reading.value);
                continue;
            }
            let Some((kind, _)) = Kind::ALL.iter().find(|it| it.1 == reading.metric) else { continue };
            // Those of all versions of HTTP together.
            let label = if *kind == Kind::Connections { Cow::Borrowed("") } else { label };
            if look.lowest.len() < MOST || look.lowest.contains_key(&(*kind, label.clone())) {
                *look.lowest.entry((*kind, label)).or_default() += reading.value;
            }
        }
        self.has_allocator |= look.lowest.keys().any(|it| it.0 == Kind::Allocated);
        if !self.window.add(look) {
            return None;
        }
        self.judge(now);
        self.say(now)
    }

    fn least(&self, kind: Kind) -> f64 {
        if kind.is_bytes() { (self.config.memory << 20) as f64 } else { self.config.count as f64 }
    }

    fn judge(&mut self, now: Instant) {
        let time = self.window.time();
        let keys: Vec<Key> = self.window.keys().cloned().collect();
        self.suspects.retain(|key, _| keys.contains(key));
        for key in keys {
            // A cache has a limit, so it is no leak itself.
            if key.0 == Kind::Cache {
                continue;
            }
            match self.window.judge(&key, self.least(key.0)) {
                Verdict::Grows(growth) => {
                    let new = Suspect { growth, per_hour: growth.per_hour, since: time, seen: now, is_sure: false };
                    let suspect = self.suspects.entry(key).or_insert(new);
                    suspect.growth = growth;
                    if !suspect.is_sure && growth.per_hour < SLOWER * suspect.per_hour {
                        // It slows down. Look again from here.
                        (suspect.per_hour, suspect.since, suspect.seen) = (growth.per_hour, time, now);
                    }
                    // Or a quarter of the longest, if the window cannot get longer.
                    let is_longer = time >= suspect.since * 3;
                    let has_lasted = now.duration_since(suspect.seen) >= self.config.window / 4;
                    suspect.is_sure |= is_longer || has_lasted;
                }
                Verdict::Stands => {
                    self.suspects.remove(&key);
                }
                Verdict::Unknown => {}
            }
        }
    }

    /// A cache that has grown in this window, and is full soon or by now.
    fn is_a_cache_filling(&self) -> bool {
        let mut caches = self.window.keys().filter(|it| it.0 == Kind::Cache);
        caches.any(|key| {
            let Some(Growth { from, to, per_hour }) = self.window.rise(key) else { return false };
            let limit = self.limits.get(&key.1).copied().unwrap_or(f64::INFINITY);
            to > from * 1.1 && (limit - to) / per_hour * 3600.0 < 2.0 * self.config.window.as_secs_f64()
        })
    }

    fn say(&mut self, now: Instant) -> Option<Said> {
        let mut sure: Vec<Key> = self.suspects.iter().filter(|it| it.1.is_sure).map(|it| it.0.clone()).collect();
        if sure.iter().all(|it| matches!(it.0, Kind::Memory | Kind::Allocated)) && self.is_a_cache_filling() {
            sure.clear();
        }
        let Some(first) = sure.first() else {
            let (keys, _) = self.said.take()?;
            let names: Vec<String> = keys.iter().map(|it| it.0.name(&it.1)).collect();
            return Some(Said::Over(names.join(", ")));
        };
        // Said already, and nothing new.
        if let Some((keys, at)) = &self.said
            && sure.iter().all(|it| keys.contains(it))
            && now.duration_since(*at) < self.config.repeat
        {
            return None;
        }
        // Of those that are not sure yet too: a task that leaks and its memory are seen one after the other.
        let mut owner = first;
        if let Some((key, _)) = self.suspects.first_key_value().filter(|it| it.0.0 < first.0) {
            owner = key;
        }
        let mut growing = String::new();
        for key in &sure {
            let it = self.suspects[key].growth;
            let number = |it| if key.0.is_bytes() { format!("{:.0} MiB", it / 1048576.0) } else { format!("{it:.0}") };
            let more = if key.0.is_bytes() {
                format!("{:.1} MiB", it.per_hour / 1048576.0)
            } else {
                format!("{:.1}", it.per_hour)
            };
            let begin = if growing.is_empty() { "" } else { ", " };
            let name = key.0.name(&key.1);
            let _ = write!(growing, "{begin}{name} {} -> {} (+{more} per hour)", number(it.from), number(it.to));
        }
        let likely = owner.0.advice(&owner.1, self.has_allocator);
        let hours = self.window.time().as_secs_f64() / 3600.0;
        self.said = Some((sure, now));
        Some(Said::May { growing, likely, hours })
    }
}

/// For the metrics: what may leak, and how fast.
#[derive(Default)]
struct Shown(Mutex<Vec<(String, f64, bool)>>);

impl Source for Shown {
    fn read(&self, readings: &mut Vec<Reading>) {
        for (what, per_hour, is_sure) in &*self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            let labels = vec![("what", what.clone().into())];
            readings.push(Reading { metric: &measure::GROWTH, labels: labels.clone(), value: *per_hour });
            readings.push(Reading { metric: &measure::GROWING, labels, value: f64::from(*is_sure) });
        }
    }
}

/// The thread that looks. It ends when this is dropped.
pub(crate) struct Watching {
    _stop: Sender<()>,
}

/// It has a thread of its own, so that it also sees a runtime that is stuck.
pub(crate) fn start(config: GrowthConfig) -> io::Result<Watching> {
    let (stop, stopped) = channel();
    std::thread::Builder::new().name("ironwire-growth".into()).spawn(move || run(config, &stopped))?;
    Ok(Watching { _stop: stop })
}

fn run(config: GrowthConfig, stopped: &Receiver<()>) {
    let interval = config.interval;
    let mut watcher = Watcher::new(config, Instant::now());
    let shown = Arc::new(Shown::default());
    let source: Arc<dyn Source> = shown.clone();
    measure::add_source(Arc::downgrade(&source));
    while stopped.recv_timeout(interval) == Err(RecvTimeoutError::Timeout) {
        match watcher.look(&measure::read(), measure::work(), Instant::now()) {
            Some(Said::May { growing, likely, hours }) => {
                let hours = format!("{hours:.1}");
                tracing::warn!(growing, hours, likely, "something keeps growing, and may be a leak");
            }
            Some(Said::Over(growing)) => tracing::info!(growing, "what kept growing has stopped"),
            None => {}
        }
        let all = watcher.suspects.iter().map(|(key, it)| (key.0.name(&key.1), it.growth.per_hour, it.is_sure));
        *shown.0.lock().unwrap_or_else(PoisonError::into_inner) = all.collect();
    }
}

struct Watched {
    name: String,
    size: Box<dyn Fn() -> usize + Send + Sync>,
}

impl Source for Watched {
    fn read(&self, readings: &mut Vec<Reading>) {
        let labels = vec![("name", self.name.clone().into())];
        readings.push(Reading { metric: &measure::WATCHED, labels, value: (self.size)() as f64 });
    }
}

/// Keeps `watch` going.
#[must_use = "it is watched until this is dropped"]
pub struct Watch {
    _watched: Arc<dyn Source>,
}

/// Shows the size of something of the application in the metrics, by this name, and warns if it keeps
/// growing: a map, a list, a channel. Only the application knows them, and a warning can then name it.
///
/// `size` is asked every 15 seconds, by a thread of its own, and must not take long.
///
/// ```
/// use ironwire_telemetry::watch;
/// use std::sync::{Arc, Mutex};
///
/// let waiting = Arc::new(Mutex::new(Vec::<String>::new()));
/// let of_it = waiting.clone();
/// let _watch = watch("waiting mails", move || of_it.lock().unwrap().len());
/// ```
pub fn watch(name: &str, size: impl Fn() -> usize + Send + Sync + 'static) -> Watch {
    let watched: Arc<dyn Source> = Arc::new(Watched { name: name.to_string(), size: Box::new(size) });
    measure::add_source(Arc::downgrade(&watched));
    Watch { _watched: watched }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: f64 = 1048576.0;

    /// Days in a moment: `numbers` says the memory in MiB, other levels, and the work of each minute.
    struct Life {
        watcher: Watcher,
        begin: Instant,
        minutes: u64,
        work: f64,
        said: Vec<(u64, Said)>,
    }

    impl Life {
        fn new() -> Life {
            Life::with(GrowthConfig::default())
        }

        fn with(config: GrowthConfig) -> Life {
            let begin = Instant::now();
            let config = GrowthConfig { interval: Duration::from_secs(60), ..config };
            Life { watcher: Watcher::new(config, begin), begin, minutes: 0, work: 0.0, said: Vec::new() }
        }

        fn live(&mut self, hours: u64, mut numbers: impl FnMut(f64) -> (Vec<(&'static Metric, f64)>, f64)) {
            for _ in 0..hours * 60 {
                self.minutes += 1;
                let (levels, work) = numbers(self.minutes as f64 / 60.0);
                self.work += work;
                let reading = |(metric, value)| {
                    let label = if metric == &measure::CACHE_SIZE || metric == &measure::CACHE_LIMIT { "c" } else { "" };
                    let labels = vec![("name", label.into())];
                    Reading { metric, labels, value }
                };
                let readings: Vec<Reading> = levels.into_iter().map(reading).collect();
                let now = self.begin + Duration::from_secs(60 * self.minutes);
                let said = self.watcher.look(&readings, self.work as u64, now);
                self.said.extend(said.map(|it| (self.minutes, it)));
            }
        }

        fn is_quiet(&self) {
            assert!(self.said.is_empty(), "{:#?}", self.said);
        }
    }

    /// Between -1 and 1, and always the same.
    fn noise(hour: f64) -> f64 {
        let it = (hour * 1234.567).sin() * 43758.5453;
        2.0 * (it - it.floor()) - 1.0
    }

    fn day(hour: f64) -> f64 {
        0.5 - 0.5 * (hour / 24.0 * std::f64::consts::TAU).cos()
    }

    #[test]
    fn a_leak_is_found_and_named_and_said_seldom() {
        let mut life = Life::new();
        // 4 MiB an hour, in noise and in the days and nights of its users.
        let leak = |hour: f64| {
            let memory = 200.0 + 4.0 * hour + 20.0 * day(hour) + 8.0 * noise(hour);
            (vec![(&measure::MEMORY, memory * MIB)], 600.0 * day(hour) + 50.0)
        };
        life.live(24 * 7, leak);
        assert!((1..=14).contains(&life.said.len()), "{:#?}", life.said);
        let (minutes, Said::May { growing, likely, .. }) = &life.said[0] else { panic!("{:?}", life.said) };
        assert!(*minutes < 72 * 60, "after {} hours", minutes / 60);
        assert!(growing.contains("memory of the process") && likely.contains("a map"), "{growing}; {likely}");
        // It is stopped by a new version of the part that leaks.
        let before = life.said.len();
        life.live(24 * 7, |hour| (vec![(&measure::MEMORY, (900.0 + 20.0 * day(hour)) * MIB)], 600.0 * day(hour) + 50.0));
        let over = life.said[before..].iter().filter(|it| matches!(it.1, Said::Over(_))).count();
        assert!(over == 1 && matches!(life.said.last(), Some((_, Said::Over(_)))), "{:#?}", life.said);
    }

    #[test]
    fn a_fast_one_is_found_soon() {
        let mut life = Life::new();
        life.live(3, |hour| {
            let levels = vec![(&measure::TASKS, 50.0 + 600.0 * hour), (&measure::MEMORY, (90.0 + 60.0 * hour) * MIB)];
            (levels, 100.0)
        });
        let (minutes, Said::May { growing, likely, .. }) = &life.said[0] else { panic!("{:?}", life.said) };
        assert!(*minutes <= 90, "{minutes}");
        // The first is the tasks, or both; the owner is the tasks.
        assert!(growing.contains("tasks") && likely.contains("tasks that never end"), "{growing}; {likely}");
        assert!(life.said.len() <= 2, "{:#?}", life.said);
    }

    #[test]
    fn what_warms_up_is_no_leak() {
        for hours in [0.1, 0.5, 1.0] {
            let mut life = Life::new();
            life.live(24 * 7, |hour| {
                let memory = 100.0 + 400.0 * (1.0 - (-hour / hours).exp()) + 5.0 * noise(hour);
                (vec![(&measure::MEMORY, memory * MIB)], 100.0)
            });
            life.is_quiet();
        }
    }

    #[test]
    fn a_task_that_leaks_with_much_memory() {
        // The memory is sure first. The tasks are not yet, but they are who holds it.
        let mut life = Life::new();
        life.live(6, |hour| {
            (vec![(&measure::TASKS, 50.0 + 160.0 * hour), (&measure::MEMORY, (90.0 + 100.0 * hour) * MIB)], 100.0)
        });
        let (_, Said::May { growing, likely, .. }) = &life.said[0] else { panic!("{:?}", life.said) };
        assert!(growing.contains("memory") && !growing.contains("tasks"), "{growing}");
        assert!(likely.contains("tasks that never end"), "{likely}");
    }

    #[test]
    fn what_is_small_is_not_worth_a_warning() {
        let mut life = Life::new();
        life.live(24 * 7, |hour| (vec![(&measure::MEMORY, (50.0 + 0.15 * hour) * MIB)], 100.0));
        life.is_quiet();
        // Unless somebody wants to know.
        let mut life = Life::with(GrowthConfig { memory: 4, ..GrowthConfig::default() });
        life.live(24 * 7, |hour| (vec![(&measure::MEMORY, (50.0 + 0.15 * hour) * MIB)], 100.0));
        assert!(!life.said.is_empty());
    }

    #[test]
    fn it_waits_as_long_as_it_is_told() {
        let warms_up = |hour: f64| (vec![(&measure::MEMORY, (100.0 + 100.0 * hour.min(5.0)) * MIB)], 100.0);
        let mut life = Life::with(GrowthConfig { warm_up: Duration::from_secs(6 * 3600), ..GrowthConfig::default() });
        life.live(48, warms_up);
        life.is_quiet();
        let mut life = Life::new();
        life.live(48, warms_up);
        assert!(!life.said.is_empty(), "so this is about the setting");
    }

    #[test]
    fn what_warms_up_for_a_day_is_taken_back() {
        let mut life = Life::new();
        life.live(24 * 7, |hour| {
            let memory = 100.0 + 400.0 * (1.0 - (-hour / 12.0).exp()) + 5.0 * noise(hour);
            (vec![(&measure::MEMORY, memory * MIB)], 100.0)
        });
        assert!(matches!(life.said.last(), Some((_, Said::Over(_)))) && life.said.len() <= 3, "{:#?}", life.said);
    }

    #[test]
    fn days_and_nights_are_no_leak() {
        // The memory follows the work, late, and never goes back all the way.
        let mut life = Life::new();
        let mut memory: f64 = 100.0;
        life.live(24 * 14, |hour| {
            let wanted = 100.0 + 300.0 * day(hour);
            memory += (wanted - memory) * if wanted > memory { 0.05 } else { 0.002 };
            (vec![(&measure::MEMORY, (memory + 5.0 * noise(hour)) * MIB)], 1000.0 * day(hour) + 10.0)
        });
        life.is_quiet();
    }

    #[test]
    fn more_users_are_no_leak() {
        let mut life = Life::new();
        life.live(24 * 7, |hour| {
            let connections = 100.0 + 10.0 * hour;
            let levels = vec![
                (&measure::MEMORY, (100.0 + connections * 0.5) * MIB),
                (&measure::HTTP_CONNECTIONS, connections),
                (&measure::TASKS, connections + 10.0),
            ];
            (levels, connections * 3.0)
        });
        life.is_quiet();
    }

    #[test]
    fn a_cache_that_fills_up_is_no_leak() {
        let mut life = Life::new();
        life.live(24 * 7, |hour| {
            let size = (1000.0 * hour).min(30_000.0);
            let levels = vec![
                (&measure::MEMORY, (100.0 + size * 0.01) * MIB),
                (&measure::CACHE_SIZE, size),
                (&measure::CACHE_LIMIT, 30_000.0),
            ];
            (levels, 100.0)
        });
        life.is_quiet();
    }

    #[test]
    fn a_step_is_no_leak() {
        let mut life = Life::new();
        life.live(24 * 7, |hour| {
            let memory = if hour < 30.0 { 100.0 } else { 500.0 };
            (vec![(&measure::MEMORY, (memory + 5.0 * noise(hour)) * MIB)], 100.0)
        });
        life.is_quiet();
    }

    #[test]
    fn it_needs_little_room() {
        let mut life = Life::new();
        life.live(24 * 60, |_| (vec![(&measure::MEMORY, 100.0 * MIB)], 100.0));
        assert!(life.watcher.window.slots.len() < SLOTS);
        let hours = life.watcher.window.time().as_secs() / 3600;
        assert!((48..=144).contains(&hours), "{hours}");
    }

    #[test]
    fn variables() {
        let from = |set: &'static [(&str, &str)]| {
            GrowthConfig::from_variables(|name| set.iter().find(|it| it.0 == name).map(|it| it.1.to_string()))
        };
        let config = from(&[("GROWTH_WATCH", "false"), ("GROWTH_MEMORY_MB", "7"), ("GROWTH_WINDOW_HOURS", "24")]).unwrap();
        assert!(!config.is_on && config.memory == 7 && config.window == Duration::from_secs(86_400));
        assert!(from(&[("GROWTH_COUNT", "many")]).unwrap_err().to_string().contains("GROWTH_COUNT"));
        assert!(from(&[("GROWTH_WINDOW_HOURS", "0")]).is_err());
    }
}
