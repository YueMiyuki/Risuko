use crate::{ShareEnvelope, ShareEvent};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{mpsc::UnboundedSender, watch};

pub(crate) const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Default)]
pub(crate) struct Cancel(Arc<watch::Sender<bool>>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }

    pub fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub async fn cancelled(&self) {
        let mut state = self.0.subscribe();
        let _ = state.wait_for(|&cancelled| cancelled).await;
    }

    // None when cancelled first, and the work is dropped
    pub async fn run<T>(&self, work: impl std::future::Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            () = self.cancelled() => None,
            done = work => Some(done),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Reporter {
    id: String,
    events: UnboundedSender<ShareEnvelope>,
}

impl Reporter {
    pub fn new(id: &str, events: UnboundedSender<ShareEnvelope>) -> Self {
        Self {
            id: id.to_string(),
            events,
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn send(&self, event: ShareEvent) {
        let _ = self.events.send(ShareEnvelope {
            id: self.id.clone(),
            event,
        });
    }

    // At most one progress event per interval, unless forced
    pub fn progress(&self, last: &mut Option<Instant>, transferred: u64, total: u64, force: bool) {
        let is_due = last.is_none_or(|at| at.elapsed() >= PROGRESS_EMIT_INTERVAL);
        if force || is_due {
            *last = Some(Instant::now());
            self.send(ShareEvent::Progress { transferred, total });
        }
    }
}

// Unique across runs and within one, for names of folders and files we create
pub(crate) fn unique_name() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    format!("{:x}-{nanos:x}-{count:x}", std::process::id())
}

pub(crate) fn is_valid_transfer_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(crate) fn concurrency(max: usize) -> usize {
    std::thread::available_parallelism()
        .map_or(4, |cores| cores.get())
        .min(max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_id_validation() {
        assert!(is_valid_transfer_id("abc-123_XYZ"));
        assert!(!is_valid_transfer_id(""));
        assert!(!is_valid_transfer_id("../x"));
        assert!(!is_valid_transfer_id("a/b"));
        assert!(!is_valid_transfer_id(&"a".repeat(65)));
    }

    #[test]
    fn the_final_progress_is_not_held_back() {
        let (events, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let report = Reporter::new("t1", events);
        let mut last = Some(Instant::now());
        report.progress(&mut last, 50, 100, false);
        assert!(seen.try_recv().is_err());
        report.progress(&mut last, 100, 100, true);
        assert!(seen.try_recv().is_ok());
    }
}
