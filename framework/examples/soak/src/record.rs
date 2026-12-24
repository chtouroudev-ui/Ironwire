//! What was seen: one line each minute in `minutes.csv`, what should not be in
//! `events.log`, and each answer that was wrong in `wrong.log`.

use crate::app::Itself;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A file has this many bytes at most. Then it becomes `.old`, in place of the one before.
const MOST_MINUTES: u64 = 20 << 20;
const MOST_EVENTS: u64 = 5 << 20;
const MOST_WRONG: u64 = 5 << 20;
/// How many events of one minute are written.
const MOST_IN_A_MINUTE: usize = 20;
/// An answer that takes longer is slow.
const SLOW: Duration = Duration::from_secs(1);

const HEAD: &str = "time,app_uptime_s,app_rss_kib,app_most_kib,app_files,app_threads,app_cached,\
    requests,wrong,unavailable,broken,slow,p50_us,p99_us,max_us,talks,outage_s,disk_free_gib";

#[derive(Default)]
struct Minute {
    /// How long each answer took, in µs.
    times: Vec<u32>,
    wrong: usize,
    unavailable: usize,
    broken: usize,
    slow: usize,
    talks: usize,
    outage: Duration,
    events: usize,
}

pub struct Record {
    folder: PathBuf,
    minute: Mutex<Minute>,
    /// No requests now, since the disk is nearly full.
    pub is_paused: AtomicBool,
}

pub enum Outcome {
    Right,
    /// The server said that it cannot now: 503.
    Unavailable,
    /// There was no answer.
    Broken(String),
    Wrong(String),
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |it| it.as_secs())
}

impl Record {
    pub fn new(folder: &str) -> Record {
        Record { folder: folder.into(), minute: Mutex::default(), is_paused: AtomicBool::new(false) }
    }

    fn minute(&self) -> std::sync::MutexGuard<'_, Minute> {
        self.minute.lock().expect("nobody panics with it")
    }

    pub fn answer(&self, what: &str, took: Duration, outcome: Outcome) {
        let event = {
            let mut minute = self.minute();
            minute.times.push(took.as_micros().min(u32::MAX.into()) as u32);
            minute.slow += usize::from(took > SLOW);
            match outcome {
                Outcome::Right if took > SLOW => Some(format!("slow: {} ms", took.as_millis())),
                Outcome::Right => None,
                Outcome::Unavailable => {
                    minute.unavailable += 1;
                    None
                }
                Outcome::Broken(why) => {
                    minute.broken += 1;
                    Some(format!("broken after {} ms: {why}", took.as_millis()))
                }
                Outcome::Wrong(why) => {
                    minute.wrong += 1;
                    Some(format!("WRONG after {} ms: {why}", took.as_millis()))
                }
            }
        };
        if let Some(event) = event {
            self.event(&format!("{what}: {event}"));
        }
    }

    pub fn talked(&self) {
        self.minute().talks += 1;
    }

    /// The application, or its database, was away for this long.
    pub fn away(&self, time: Duration) {
        self.minute().outage += time;
    }

    /// An answer that was wrong or missing, with all that there is to say. Slow ones take no room from it.
    pub fn wrong(&self, text: &str) {
        let text: String = text.chars().map(|it| if it.is_control() { ' ' } else { it }).collect();
        self.write("wrong.log", MOST_WRONG, "", &format!("{} {text}", now()));
    }

    /// One of the few events that are always written.
    pub fn note(&self, text: &str) {
        self.write("events.log", MOST_EVENTS, "", &format!("{} {text}", now()));
    }

    fn event(&self, text: &str) {
        let count = {
            let mut minute = self.minute();
            minute.events += 1;
            minute.events
        };
        if count <= MOST_IN_A_MINUTE {
            let text: String = text.chars().take(500).map(|it| if it.is_control() { ' ' } else { it }).collect();
            self.write("events.log", MOST_EVENTS, "", &format!("{} {text}", now()));
        }
    }

    /// Ends the minute.
    pub fn end(&self, app: Option<Itself>) {
        let mut minute = std::mem::take(&mut *self.minute());
        minute.times.sort_unstable();
        let at = |part: f64| {
            let last = minute.times.len().saturating_sub(1);
            minute.times.get((last as f64 * part) as usize).copied().unwrap_or(0)
        };
        let app = app.map_or(",,,,,".to_string(), |it| {
            let uptime = it.now.saturating_sub(it.started);
            format!("{uptime},{},{},{},{},{}", it.rss_kib, it.most_kib, it.files, it.threads, it.cached)
        });
        let line = format!(
            "{},{app},{},{},{},{},{},{},{},{},{},{},{:.1}",
            now(),
            minute.times.len(),
            minute.wrong,
            minute.unavailable,
            minute.broken,
            minute.slow,
            at(0.5),
            at(0.99),
            at(1.0),
            minute.talks,
            minute.outage.as_secs(),
            free_gib().unwrap_or(-1.0),
        );
        if minute.events > MOST_IN_A_MINUTE {
            let text = format!("{} and {} more events", now(), minute.events - MOST_IN_A_MINUTE);
            self.write("events.log", MOST_EVENTS, "", &text);
        }
        self.write("minutes.csv", MOST_MINUTES, HEAD, &line);
    }

    /// Stops the requests while the disk is nearly full.
    pub fn look_at_the_disk(&self) {
        let Some(free) = free_gib() else { return };
        let was = self.is_paused.load(Ordering::Relaxed);
        let is = free < if was { 7.0 } else { 6.0 };
        if was != is {
            self.is_paused.store(is, Ordering::Relaxed);
            self.note(&format!("{:.1} GiB free: {}", free, if is { "paused" } else { "on again" }));
        }
    }

    fn write(&self, name: &str, most: u64, head: &str, line: &str) {
        let path = self.folder.join(name);
        if std::fs::metadata(&path).is_ok_and(|it| it.len() > most) {
            let _ = std::fs::rename(&path, self.folder.join(format!("{name}.old")));
        }
        if let Err(error) = append(&path, head, line) {
            tracing::error!(%error, "cannot write what was seen");
        }
    }
}

fn append(path: &Path, head: &str, line: &str) -> std::io::Result<()> {
    let mut file: File = OpenOptions::new().create(true).append(true).open(path)?;
    let text = match file.metadata()?.len() {
        0 if !head.is_empty() => format!("{head}\n{line}\n"),
        _ => format!("{line}\n"),
    };
    file.write_all(text.as_bytes())
}

/// What is left on the disk of the containers, which is `/` of the machine.
fn free_gib() -> Option<f64> {
    let stat = rustix::fs::statvfs("/").ok()?;
    Some(stat.f_bavail as f64 * stat.f_frsize as f64 / f64::from(1 << 30))
}
