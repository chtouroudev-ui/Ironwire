//! What the allocator says about itself.

use crate::is_on;
use ironwire_web::BoxError;
use ironwire_web::measure::{self, Metric, Reading, Source};
use std::sync::{Arc, OnceLock};
use tikv_jemalloc_ctl::{epoch, stats};

struct Numbers;

impl Source for Numbers {
    fn read(&self, readings: &mut Vec<Reading>) {
        // The numbers are those of the last time that this was called.
        if epoch::advance().is_err() {
            return;
        }
        let mut say = |metric: &'static Metric, value: tikv_jemalloc_ctl::Result<usize>| {
            readings.extend(value.ok().map(|it| Reading { metric, labels: Vec::new(), value: it as f64 }));
        };
        say(&measure::ALLOCATED, stats::allocated::read());
        say(&measure::ACTIVE, stats::active::read());
        say(&measure::RETAINED, stats::retained::read());
    }
}

pub(crate) fn measure() -> Result<(), BoxError> {
    static NUMBERS: OnceLock<Arc<dyn Source>> = OnceLock::new();
    is_on()?;
    NUMBERS.get_or_init(|| {
        let source: Arc<dyn Source> = Arc::new(Numbers);
        measure::add_source(Arc::downgrade(&source));
        source
    });
    Ok(())
}
