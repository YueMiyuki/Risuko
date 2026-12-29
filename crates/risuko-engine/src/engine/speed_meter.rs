use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::http::spawn_speed_tracker;
use super::job::Progress;

pub(crate) struct SpeedMeter<'a> {
    progress: &'a Progress,
    // only bytes off the network, so what a resume finds on disk is no burst of speed
    received: Arc<AtomicU64>,
    task: tokio::task::JoinHandle<()>,
}

impl<'a> SpeedMeter<'a> {
    pub fn start(progress: &'a Progress, cancel: &CancellationToken) -> Self {
        let received = Arc::new(AtomicU64::new(0));
        let task = spawn_speed_tracker(received.clone(), progress.speed.clone(), cancel.clone());
        Self {
            progress,
            received,
            task,
        }
    }

    pub fn received(&self) -> &AtomicU64 {
        &self.received
    }
}

impl Drop for SpeedMeter<'_> {
    fn drop(&mut self) {
        self.task.abort();
        self.progress.speed.store(0, Ordering::Relaxed);
        self.progress.connections.store(0, Ordering::Relaxed);
    }
}
