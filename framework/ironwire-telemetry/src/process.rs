//! What the process uses, as Linux and Tokio say.

use ironwire_web::measure::{self, Label, Metric, Reading, Source};
use std::time::Instant;
use tokio::runtime::Handle;

pub(crate) struct Process {
    begin: Instant,
    /// None if this was started outside a runtime.
    tokio: Option<Handle>,
}

impl Process {
    pub fn new() -> Process {
        Process { begin: Instant::now(), tokio: Handle::try_current().ok() }
    }
}

/// The name of the machine or container, which stays the same when that starts again. Where the process
/// is not alone, with its number.
pub(crate) fn instance() -> String {
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let host = if host.trim().is_empty() { "unknown" } else { host.trim() };
    match std::process::id() {
        1 => host.to_string(),
        id => format!("{host}:{id}"),
    }
}

/// A number after a name in a file such as `/proc/self/status`.
fn after(text: &str, name: &str) -> Option<f64> {
    let line = text.lines().find_map(|it| it.strip_prefix(name))?;
    line.split_whitespace().next()?.parse().ok()
}

/// Without the one that counts them.
fn descriptors() -> Option<usize> {
    std::fs::read_dir("/proc/self/fd").ok().map(|it| it.count().saturating_sub(1))
}

/// The seconds of processors, for the program and for the kernel. Linux counts in 1/100 s, on all
/// machines that this runs on.
fn processors() -> Option<(f64, f64)> {
    let text = std::fs::read_to_string("/proc/self/stat").ok()?;
    // The name of the program can have spaces and brackets in it. What follows begins with field 3.
    let mut fields = text.rsplit_once(')')?.1.split_whitespace().skip(11);
    let mut next = || fields.next()?.parse::<f64>().ok().map(|it| it / 100.0);
    Some((next()?, next()?))
}

impl Source for Process {
    fn read(&self, readings: &mut Vec<Reading>) {
        let mut say = |metric: &'static Metric, labels: Vec<Label>, value: Option<f64>| {
            readings.extend(value.map(|value| Reading { metric, labels, value }));
        };
        let none = Vec::new;
        say(&measure::UPTIME, none(), Some(self.begin.elapsed().as_secs_f64()));
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        say(&measure::MEMORY, none(), after(&status, "VmRSS:").map(|it| it * 1024.0));
        say(&measure::THREADS, none(), after(&status, "Threads:"));
        say(&measure::DESCRIPTORS, none(), descriptors().map(|it| it as f64));
        let limits = std::fs::read_to_string("/proc/self/limits").unwrap_or_default();
        say(&measure::DESCRIPTORS_LIMIT, none(), after(&limits, "Max open files"));
        if let Some((user, system)) = processors() {
            say(&measure::CPU, vec![("cpu.mode", "user".into())], Some(user));
            say(&measure::CPU, vec![("cpu.mode", "system".into())], Some(system));
        }
        if let Some(tokio) = &self.tokio {
            let metrics = tokio.metrics();
            let busy: f64 =
                (0..metrics.num_workers()).map(|it| metrics.worker_total_busy_duration(it).as_secs_f64()).sum();
            say(&measure::TASKS, none(), Some(metrics.num_alive_tasks() as f64));
            say(&measure::WORKERS, none(), Some(metrics.num_workers() as f64));
            say(&measure::BUSY, none(), Some(busy));
            say(&measure::QUEUED, none(), Some(metrics.global_queue_depth() as f64));
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn says_something_about_each() {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).build().unwrap();
        let process = runtime.block_on(async { Process::new() });
        let mut readings = Vec::new();
        process.read(&mut readings);
        let of = |metric: &Metric| readings.iter().filter(|it| it.metric == metric).map(|it| it.value).sum::<f64>();
        assert!(of(&measure::MEMORY) > 100_000.0);
        assert!(of(&measure::THREADS) >= 3.0 && of(&measure::DESCRIPTORS) >= 3.0);
        assert!(of(&measure::DESCRIPTORS_LIMIT) >= of(&measure::DESCRIPTORS));
        assert_eq!(of(&measure::WORKERS), 2.0);
        assert_eq!(readings.iter().filter(|it| it.metric == &measure::CPU).count(), 2);
        let files: Vec<_> = (0..7).map(|_| std::fs::File::open("/dev/null").unwrap()).collect();
        let before = of(&measure::DESCRIPTORS);
        let mut readings = Vec::new();
        process.read(&mut readings);
        let now = readings.iter().find(|it| it.metric == &measure::DESCRIPTORS).unwrap().value;
        assert_eq!(now, before + 7.0);
        drop(files);
    }
}
