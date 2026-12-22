//! Work that goes on next to the server.

use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinSet;

/// The jobs of this instance, until this is stopped or dropped.
#[must_use = "the jobs end when this is dropped"]
#[derive(Debug)]
pub struct Background {
    pub(crate) stop: watch::Sender<bool>,
    pub(crate) tasks: JoinSet<()>,
}

impl Background {
    /// Begins no other run, and waits for those that have begun, for
    /// `Jobs::stop_timeout`. One that takes longer is stopped, and another instance
    /// does it again. Call it before `Database::close`.
    pub async fn stop(mut self) {
        self.stop.send_replace(true);
        while let Some(result) = self.tasks.join_next().await {
            if result.is_err() {
                tracing::error!("the work of a job panicked");
            }
        }
    }
}

/// Tells the work when to stop.
#[derive(Clone)]
pub(crate) struct Stop(pub watch::Receiver<bool>);

impl Stop {
    /// Done once the work should stop, then always.
    pub async fn wait(&mut self) {
        // An error means that the `Background` was dropped.
        let _ = self.0.wait_for(|it| *it).await;
    }

    /// Whether the work should stop, after this time at most.
    pub async fn wait_for(&mut self, time: Duration) -> bool {
        tokio::time::timeout(time, self.wait()).await.is_ok()
    }
}
