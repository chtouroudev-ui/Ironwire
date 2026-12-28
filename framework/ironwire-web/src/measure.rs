//! Where the crates of the framework say what goes on in them, and where a program for metrics
//! reads it.
//!
//! `ironwire-telemetry` is one. Without it, `time` does nothing, and the rest is a few numbers
//! that nobody reads. No label may come from outside, or each could be a metric of its own.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

/// What the numbers of a metric are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// How long something took, in seconds: a histogram.
    Time,
    /// How often something has happened. It only goes up.
    Count,
    /// How much there is now.
    Level,
}

/// Something that is measured.
#[derive(Debug, PartialEq, Eq)]
pub struct Metric {
    /// That of OpenTelemetry's semantic conventions, where there is one.
    pub name: &'static str,
    pub kind: Kind,
    /// In the spelling of UCUM, as OpenTelemetry wants it.
    pub unit: &'static str,
    pub help: &'static str,
}

macro_rules! metrics {
    ($($constant:ident $name:literal $kind:ident $unit:literal $help:literal;)*) => {
        $(#[doc = $help] pub static $constant: Metric =
            Metric { name: $name, kind: Kind::$kind, unit: $unit, help: $help };)*
        /// All of them.
        pub static ALL: &[&Metric] = &[$(&$constant),*];
    };
}

metrics! {
    HTTP_ACTIVE "http.server.active_requests" Level "{request}" "Requests that have no answer yet";
    HTTP_CONNECTIONS "ironwire.http.connections" Level "{connection}" "Open connections, by version of HTTP";
    HTTP_CONNECTIONS_LIMIT "ironwire.http.connections.limit" Level "{connection}" "How many connections there may be";
    HTTP_BODIES "ironwire.http.bodies" Level "By" "Bodies of requests in memory";
    HTTP_UNSENT "ironwire.http.unsent" Level "By" "Answers that clients of HTTP/2 and HTTP/3 have not taken yet";
    HTTP_REFUSED "ironwire.http.refused" Count "{refusal}" "Requests and connections that were refused before a handler saw them, by reason";
    UPGRADED "ironwire.http.upgraded" Level "{connection}" "Connections that have left HTTP, such as for WebSocket";
    DB_TIME "db.client.operation.duration" Time "s" "How long statements took";
    DB_CONNECTIONS "db.client.connection.count" Level "{connection}" "Connections of the pool, idle or used";
    DB_CONNECTIONS_LIMIT "db.client.connection.max" Level "{connection}" "How many connections the pool may have";
    DB_WAITING "db.client.connection.pending_requests" Level "{request}" "Those who wait for a connection of the pool";
    DB_WAIT "db.client.connection.wait_time" Time "s" "How long they waited";
    DB_TIMEOUTS "db.client.connection.timeouts" Count "{timeout}" "Those who waited for nothing";
    DB_ERRORS "ironwire.db.errors" Count "{error}" "Errors of the database, by kind";
    CLIENT_TIME "http.client.request.duration" Time "s" "How long requests to other services took";
    CLIENT_OPEN "ironwire.client.circuits.open" Level "{service}" "Services that are left alone since they do not work";
    CLIENT_REFUSED "ironwire.client.refused" Count "{request}" "Requests that were not sent to such a service";
    GRPC_SERVED "rpc.server.call.duration" Time "s" "How long gRPC calls took to answer";
    GRPC_CALLED "rpc.client.call.duration" Time "s" "How long gRPC calls to other services took";
    EVENTS_SENT "messaging.client.sent.messages" Count "{message}" "Events that the broker has taken";
    EVENTS_TIME "messaging.process.duration" Time "s" "How long events took to handle";
    EVENTS_GIVEN_UP "ironwire.events.given_up" Count "{event}" "Events that failed too often, and were put aside";
    EVENTS_LAG "ironwire.events.lag" Level "{event}" "Events that a consumer has not handled yet";
    OUTBOX "ironwire.outbox.events" Level "{event}" "Events that wait to be sent (100,001 is that or more)";
    OUTBOX_AGE "ironwire.outbox.age" Level "s" "For how long the oldest of them has been seen waiting";
    OUTBOX_ASIDE "ironwire.outbox.aside" Level "{event}" "Events that are too long for the broker, and stay";
    SAGA_OPEN "ironwire.saga.open" Level "{saga}" "Sagas that are not over (100,001 is that or more)";
    SAGA_STUCK "ironwire.saga.stuck" Level "{saga}" "Those that wait for a person";
    SAGA_ENDED "ironwire.saga.ended" Count "{saga}" "Sagas that are over, by name and result";
    JOB_TIME "ironwire.job.duration" Time "s" "How long jobs took, by job and result";
    CACHE_ASKED "ironwire.cache.asked" Count "{request}" "How often somebody asked a cache for a value";
    CACHE_LOADED "ironwire.cache.loaded" Count "{request}" "How often it did not have the value";
    CACHE_SIZE "ironwire.cache.size" Level "{unit}" "How much of its limit a cache uses";
    CACHE_LIMIT "ironwire.cache.limit" Level "{unit}" "The limit of a cache";
    LIMITED "ironwire.limit.refused" Count "{request}" "Requests over a limit of a client, by the name of the limit, or that it could not count";
    ONCE "ironwire.idempotency.requests" Count "{request}" "Requests with an Idempotency-Key: first, again, too_soon or not_the_same";
    AUDIT_AGE "ironwire.audit.waiting" Level "s" "For how long the oldest entry of the audit log waits to be chained";
    FILES_BYTES "ironwire.files.transferred" Count "By" "Bytes of files that were saved or opened, by direction";
    FILES_REFUSED "ironwire.files.refused" Count "{upload}" "Forms with files that were refused, by reason";
    TOOL_CALLS "ironwire.mcp.calls" Count "{call}" "Calls of tools by AI assistants, by tool and how they ended";
    SSE_STREAMS "ironwire.sse.streams" Level "{stream}" "Pages and other clients that follow a feed of ironwire-sse, by feed";
    SSE_MISSED "ironwire.sse.missed" Count "{stream}" "Those that were told that they have missed events, by feed";
    MEMORY "process.memory.usage" Level "By" "Physical memory that the process has";
    DESCRIPTORS "process.unix.file_descriptor.count" Level "{file_descriptor}" "Open files, sockets and pipes";
    DESCRIPTORS_LIMIT "ironwire.process.descriptors.limit" Level "{file_descriptor}" "How many there may be";
    THREADS "process.thread.count" Level "{thread}" "Threads of the process";
    CPU "process.cpu.time" Count "s" "Time of processors that the process has used";
    UPTIME "process.uptime" Level "s" "For how long the process has been running";
    TASKS "ironwire.tokio.tasks" Level "{task}" "Tasks of Tokio that have not ended";
    WORKERS "ironwire.tokio.workers" Level "{thread}" "Threads that run them";
    BUSY "ironwire.tokio.busy" Count "s" "Time that these threads were not idle, together";
    QUEUED "ironwire.tokio.queue" Level "{task}" "Tasks that wait for any of them";
    ALLOCATED "ironwire.allocator.allocated" Level "By" "What the program has asked for and not given back";
    ACTIVE "ironwire.allocator.active" Level "By" "Pages with something of that";
    RETAINED "ironwire.allocator.retained" Level "By" "Addresses that the allocator keeps, without memory behind them";
    WATCHED "ironwire.watched" Level "{item}" "What the application itself gave to `watch`, by name";
    GROWING "ironwire.growing" Level "" "1 for what has grown for long enough to look like a leak";
    GROWTH "ironwire.growth.per_hour" Level "" "How much that grows in an hour, in its own unit";
}

/// The name of what is measured, and what it is this time.
pub type Label = (&'static str, Cow<'static, str>);

/// One number.
#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    pub metric: &'static Metric,
    pub labels: Vec<Label>,
    pub value: f64,
}

/// What can say how things are now. It is asked by another thread, and may not wait.
pub trait Source: Send + Sync {
    fn read(&self, readings: &mut Vec<Reading>);
}

/// Something that each request writes, away from what each request reads: or each processor would have to fetch
/// that again and again.
#[derive(Debug, Default)]
#[repr(align(128))]
pub struct Apart<T>(pub T);

/// One number that somebody sets now and then, and that is gone with who has this.
#[derive(Debug)]
pub struct Level {
    metric: &'static Metric,
    labels: Vec<Label>,
    /// None as long as nobody knows it.
    value: Mutex<Option<f64>>,
}

impl Level {
    pub fn new(metric: &'static Metric, labels: Vec<Label>) -> Arc<Level> {
        let level = Arc::new(Level { metric, labels, value: Mutex::new(None) });
        let source: Arc<dyn Source> = level.clone();
        add_source(Arc::downgrade(&source));
        level
    }

    pub fn set(&self, value: impl Into<Option<f64>>) {
        *lock(&self.value) = value.into();
    }
}

impl Source for Level {
    fn read(&self, readings: &mut Vec<Reading>) {
        if let Some(value) = *lock(&self.value) {
            readings.push(Reading { metric: self.metric, labels: self.labels.clone(), value });
        }
    }
}

static SOURCES: Mutex<Vec<Weak<dyn Source>>> = Mutex::new(Vec::new());
/// By the name of the metric and its labels.
type Counts = BTreeMap<(&'static str, Vec<Label>), (&'static Metric, f64)>;
static COUNTS: Mutex<Counts> = Mutex::new(BTreeMap::new());
/// A count with more different labels than this is a mistake, and the others are left out.
const MOST_COUNTS: usize = 2000;
static WORK: Apart<AtomicU64> = Apart(AtomicU64::new(0));
static RECORDER: OnceLock<Recorder> = OnceLock::new();

/// Takes a time, in seconds.
pub type Recorder = fn(&'static Metric, &[(&'static str, &str)], f64);

fn lock<T: ?Sized>(it: &Mutex<T>) -> MutexGuard<'_, T> {
    it.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Asks this one too from now on, until it is dropped.
pub fn add_source(source: Weak<dyn Source>) {
    let mut sources = lock(&SOURCES);
    sources.retain(|it| it.strong_count() > 0);
    sources.push(source);
}

/// All levels and counts. Two with the same name and labels, such as of two pools, are one.
pub fn read() -> Vec<Reading> {
    // Not under the lock, since a source could be the last owner of something.
    let sources = lock(&SOURCES).clone();
    let mut all = Vec::new();
    for source in sources.iter().filter_map(Weak::upgrade) {
        // It can be the application's, such as a `lock().unwrap()` after a panic of somebody else. The others
        // still have something to say.
        let before = all.len();
        if catch_unwind(AssertUnwindSafe(|| source.read(&mut all))).is_err() {
            all.truncate(before);
        }
    }
    let mut readings: Vec<Reading> = Vec::new();
    let counts = lock(&COUNTS).iter().map(count_of).collect::<Vec<_>>();
    for new in all.into_iter().chain(counts) {
        match readings.iter_mut().find(|it| it.metric == new.metric && it.labels == new.labels) {
            Some(it) => it.value += new.value,
            None => readings.push(new),
        }
    }
    readings
}

fn count_of(((_, labels), (metric, value)): (&(&'static str, Vec<Label>), &(&'static Metric, f64))) -> Reading {
    Reading { metric, labels: labels.clone(), value: *value }
}

/// Counts one more.
pub fn count(metric: &'static Metric, labels: &[Label]) {
    add(metric, labels, 1.0);
}

/// Counts some more.
pub fn add(metric: &'static Metric, labels: &[Label], more: f64) {
    let mut counts = lock(&COUNTS);
    let key = (metric.name, labels.to_vec());
    if let Some(it) = counts.get_mut(&key) {
        it.1 += more;
    } else if counts.len() < MOST_COUNTS {
        counts.insert(key, (metric, more));
    }
}

/// Whether somebody wants to know how long things take.
pub fn is_timed() -> bool {
    RECORDER.get().is_some()
}

/// Says how long something took.
pub fn time(metric: &'static Metric, labels: &[(&'static str, &str)], time: Duration) {
    if let Some(record) = RECORDER.get() {
        record(metric, labels, time.as_secs_f64());
    }
}

/// Sets who is told by `time`. False if there is one already.
pub fn set_recorder(recorder: Recorder) -> bool {
    RECORDER.set(recorder).is_ok()
}

static DATABASES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// Says that the program uses this kind of database, by the name that OpenTelemetry has for it.
pub fn uses_database(name: &'static str) {
    let mut all = lock(&DATABASES);
    if !all.contains(&name) {
        all.push(name);
    }
}

/// The kind of database that a statement is for, which SQLx does not say. None if there are two.
pub fn database() -> Option<&'static str> {
    match lock(&DATABASES)[..] {
        [one] => Some(one),
        _ => None,
    }
}

/// A method that a label can have: any other could be made up, and each would be a metric of its own.
pub fn method(method: &http::Method) -> &'static str {
    let known = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE", "CONNECT"];
    known.into_iter().find(|it| method == it).unwrap_or("_OTHER")
}

/// Says that a request, an event or a job was dealt with.
pub fn worked() {
    WORK.0.fetch_add(1, Ordering::Relaxed);
}

/// How much was dealt with since the start: that is how a time with much to do is told from one
/// with little.
pub fn work() -> u64 {
    WORK.0.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_and_counts() {
        struct Pool(f64);
        impl Source for Pool {
            fn read(&self, readings: &mut Vec<Reading>) {
                readings.push(Reading { metric: &DB_WAITING, labels: vec![], value: self.0 });
            }
        }
        let of = |metric: &Metric| read().iter().filter(|it| it.metric == metric).map(|it| it.value).collect::<Vec<_>>();
        let (one, two): (Arc<dyn Source>, Arc<dyn Source>) = (Arc::new(Pool(1.0)), Arc::new(Pool(2.0)));
        add_source(Arc::downgrade(&one));
        add_source(Arc::downgrade(&two));
        assert_eq!(of(&DB_WAITING), [3.0]);
        drop(one);
        assert_eq!(of(&DB_WAITING), [2.0]);
        count(&JOB_TIME, &[("job", "a".into())]);
        count(&JOB_TIME, &[("job", "a".into())]);
        count(&JOB_TIME, &[("job", "b".into())]);
        assert_eq!(of(&JOB_TIME), [2.0, 1.0]);
        // One that has ended gives what it has counted to the others, and it is still one number.
        struct Asked;
        impl Source for Asked {
            fn read(&self, readings: &mut Vec<Reading>) {
                readings.push(Reading { metric: &JOB_TIME, labels: vec![("job", "a".into())], value: 5.0 });
            }
        }
        struct Broken;
        impl Source for Broken {
            fn read(&self, readings: &mut Vec<Reading>) {
                readings.push(Reading { metric: &JOB_TIME, labels: vec![("job", "a".into())], value: 100.0 });
                panic!("on purpose");
            }
        }
        let (asked, broken): (Arc<dyn Source>, Arc<dyn Source>) = (Arc::new(Asked), Arc::new(Broken));
        add_source(Arc::downgrade(&broken));
        add_source(Arc::downgrade(&asked));
        assert_eq!(of(&JOB_TIME), [7.0, 1.0]);
        drop((asked, broken));
        // However many there are, they do not fill the memory.
        for number in 0..3 * MOST_COUNTS {
            count(&JOB_TIME, &[("job", number.to_string().into())]);
        }
        assert!(lock(&COUNTS).len() <= MOST_COUNTS);
    }

    #[test]
    fn a_method_that_is_made_up_has_no_name() {
        assert_eq!(method(&http::Method::PATCH), "PATCH");
        assert_eq!(method(&http::Method::from_bytes(b"X1234").unwrap()), "_OTHER");
    }

    #[test]
    fn names_are_there_once() {
        let mut names: Vec<_> = ALL.iter().map(|it| it.name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), ALL.len());
    }
}
