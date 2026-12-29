use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::task::JoinHandle;

const RETRY_AFTER: [Duration; 2] = [Duration::from_secs(60), Duration::from_secs(300)];
const RETRY_AT_MOST: Duration = Duration::from_secs(1800);
const RETIRE_WAIT: Duration = Duration::from_secs(10);
const CLOSE_WAIT: Duration = Duration::from_secs(3);

pub(crate) trait PortMapping: Send + 'static {
    // The time until the next renewal, or None if nothing got mapped
    fn map(&mut self) -> impl Future<Output = Option<Duration>> + Send;
    fn mapped(&self) -> usize;
    fn release(&mut self) -> impl Future<Output = ()> + Send;
}

pub(crate) struct Forwarder {
    _stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
    mapped: Arc<AtomicUsize>,
    attempts: Arc<AtomicUsize>,
}

impl Forwarder {
    pub(crate) fn spawn(mapping: impl PortMapping, after: Option<JoinHandle<()>>) -> Self {
        let (stop, stopped) = oneshot::channel();
        let mapped = Arc::new(AtomicUsize::new(0));
        let attempts = Arc::new(AtomicUsize::new(0));
        let counts = (mapped.clone(), attempts.clone());
        let task = tokio::spawn(async move {
            // The one before must not delete what this one is about to map
            if let Some(previous) = after {
                let _ = tokio::time::timeout(RETIRE_WAIT, previous).await;
            }
            keep_mapped(mapping, stopped, &counts.0, &counts.1).await;
        });
        Self {
            _stop: stop,
            task,
            mapped,
            attempts,
        }
    }

    pub(crate) fn mapping_count(&self) -> usize {
        self.mapped.load(Ordering::Relaxed)
    }

    pub(crate) fn attempts(&self) -> usize {
        self.attempts.load(Ordering::Relaxed)
    }

    pub(crate) fn retire(self) -> Option<JoinHandle<()>> {
        Some(self.task)
    }

    pub(crate) async fn close(self) {
        if let Some(task) = self.retire() {
            let _ = tokio::time::timeout(CLOSE_WAIT, task).await;
        }
    }
}

fn next_pass_delay(failures: usize, renewal: Duration) -> Duration {
    match failures.checked_sub(1) {
        None => renewal,
        Some(retry) => RETRY_AFTER.get(retry).copied().unwrap_or(RETRY_AT_MOST),
    }
}

async fn keep_mapped(
    mut mapping: impl PortMapping,
    mut stopped: oneshot::Receiver<()>,
    mapped: &AtomicUsize,
    attempts: &AtomicUsize,
) {
    let mut failures = 0usize;
    let mut delay = Duration::ZERO;
    loop {
        tokio::select! {
            biased;
            _ = &mut stopped => break,
            _ = tokio::time::sleep(delay) => {}
        }
        // A pass can take seconds, and closing must still get to the release
        let renewal = tokio::select! {
            biased;
            _ = &mut stopped => break,
            renewal = mapping.map() => renewal,
        };
        failures = match renewal {
            Some(_) => 0,
            None => failures.saturating_add(1),
        };
        mapped.store(mapping.mapped(), Ordering::Relaxed);
        attempts.fetch_add(1, Ordering::Relaxed);
        delay = next_pass_delay(failures, renewal.unwrap_or_default());
    }
    mapping.release().await;
    mapped.store(0, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pass_delay_backs_off_without_a_gateway() {
        let renewal = Duration::from_secs(150);
        assert_eq!(next_pass_delay(0, renewal), renewal);
        assert_eq!(next_pass_delay(1, renewal), Duration::from_secs(60));
        assert_eq!(next_pass_delay(2, renewal), Duration::from_secs(300));
        assert_eq!(next_pass_delay(9, renewal), Duration::from_secs(1800));
    }

    struct StuckRenewal {
        passes: usize,
        released: Arc<AtomicUsize>,
    }

    impl PortMapping for StuckRenewal {
        async fn map(&mut self) -> Option<Duration> {
            self.passes += 1;
            if self.passes > 1 {
                std::future::pending::<()>().await;
            }
            Some(Duration::from_millis(1))
        }

        fn mapped(&self) -> usize {
            1
        }

        async fn release(&mut self) {
            self.released.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn closing_during_a_renewal_still_releases() {
        let released = Arc::new(AtomicUsize::new(0));
        let mapping = StuckRenewal {
            passes: 0,
            released: released.clone(),
        };
        let forwarder = Forwarder::spawn(mapping, None);
        tokio::time::sleep(Duration::from_secs(1)).await;
        forwarder.close().await;
        assert_eq!(released.load(Ordering::Relaxed), 1);
    }
}
