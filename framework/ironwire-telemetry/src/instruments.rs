//! Gives OpenTelemetry what the crates of the framework measure.

use ironwire_web::measure::{self, Kind, Metric, Reading};
use opentelemetry::metrics::{AsyncInstrument, Histogram, Meter};
use opentelemetry::{KeyValue, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// The bounds that the semantic conventions ask for, for requests and for statements.
const REQUEST: [f64; 14] = [0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0];
const DATABASE: [f64; 9] = [0.001, 0.005, 0.01, 0.05, 0.1, 0.5, 1.0, 5.0, 10.0];
const JOB: [f64; 9] = [0.1, 1.0, 5.0, 15.0, 60.0, 300.0, 900.0, 3600.0, 14_400.0];

static TIMES: OnceLock<HashMap<&'static str, Histogram<f64>>> = OnceLock::new();

/// One reading of all serves all instruments that are asked in the same moment.
#[derive(Default)]
struct Snapshot(Mutex<Option<(Instant, Arc<Vec<Reading>>)>>);

impl Snapshot {
    fn get(&self) -> Arc<Vec<Reading>> {
        let mut last = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, readings)) = last.as_ref().filter(|it| it.0.elapsed() < Duration::from_millis(200)) {
            return readings.clone();
        }
        let readings = Arc::new(measure::read());
        *last = Some((Instant::now(), readings.clone()));
        readings
    }
}

/// Makes one instrument for each metric.
pub(crate) fn make(meter: &Meter) {
    let snapshot = Arc::new(Snapshot::default());
    let mut times = HashMap::new();
    for &metric in measure::ALL {
        let snapshot = snapshot.clone();
        let observe = move |it: &dyn AsyncInstrument<f64>| {
            for reading in snapshot.get().iter().filter(|it| it.metric == metric) {
                let labels = reading.labels.iter().map(|(name, value)| KeyValue::new(*name, Value::from(value.clone())));
                it.observe(reading.value, &labels.collect::<Vec<_>>());
            }
        };
        match metric.kind {
            Kind::Time => {
                let bounds: &[f64] = match metric.name.split('.').next() {
                    Some("db") => &DATABASE,
                    Some("ironwire") => &JOB,
                    _ => &REQUEST,
                };
                let it = meter.f64_histogram(metric.name).with_unit(metric.unit).with_description(metric.help);
                times.insert(metric.name, it.with_boundaries(bounds.to_vec()).build());
            }
            Kind::Count => {
                let it = meter.f64_observable_counter(metric.name).with_unit(metric.unit);
                it.with_description(metric.help).with_callback(observe).build();
            }
            Kind::Level => {
                let it = meter.f64_observable_up_down_counter(metric.name).with_unit(metric.unit);
                it.with_description(metric.help).with_callback(observe).build();
            }
        }
    }
    if TIMES.set(times).is_ok() {
        measure::set_recorder(record);
    }
}

fn record(metric: &'static Metric, labels: &[(&'static str, &str)], seconds: f64) {
    if let Some(it) = TIMES.get().and_then(|it| it.get(metric.name)) {
        let labels: Vec<_> = labels.iter().map(|(name, value)| KeyValue::new(*name, value.to_string())).collect();
        it.record(seconds, &labels);
    }
}
