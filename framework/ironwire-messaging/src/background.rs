//! Work that goes on next to the server.

use tokio::sync::watch;
use tokio::task::JoinHandle;

/// Work that goes on until this is stopped, or dropped.
#[must_use = "it ends when this is dropped"]
#[derive(Debug)]
pub struct Background {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl Background {
    /// For the other crates here.
    #[doc(hidden)]
    pub fn start<F: Future<Output = ()> + Send + 'static>(work: impl FnOnce(Stop) -> F) -> Background {
        let (stop, stopped) = watch::channel(false);
        Background { stop, task: tokio::spawn(work(Stop(stopped))) }
    }

    /// Lets it finish what it has begun, and nothing more.
    pub async fn stop(self) {
        self.stop.send_replace(true);
        if self.task.await.is_err() {
            tracing::error!("work in the background panicked");
        }
    }
}

/// Tells the work when to stop.
#[doc(hidden)]
#[derive(Clone)]
pub struct Stop(watch::Receiver<bool>);

impl Stop {
    /// Done once the work should stop, then always.
    pub async fn wait(&mut self) {
        // An error means that the `Background` was dropped.
        let _ = self.0.wait_for(|it| *it).await;
    }

    /// Whether the work should stop, after this time at most.
    pub async fn wait_for(&mut self, time: std::time::Duration) -> bool {
        tokio::time::timeout(time, self.wait()).await.is_ok()
    }
}
