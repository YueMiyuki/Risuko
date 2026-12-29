use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use super::settings::Stall;
use crate::engine::job::Progress;
use crate::engine::speed_limiter::{SpeedEma, MIN_EMA_SAMPLE_SECS};

async fn sample(completed: &AtomicU64, speed: &AtomicU64, mut on_sample: impl FnMut(u64, Instant)) {
    let mut last = (completed.load(Ordering::Relaxed), Instant::now());
    let mut ema = SpeedEma::new();
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let now = Instant::now();
        let elapsed = now.duration_since(last.1).as_secs_f64();
        if elapsed >= MIN_EMA_SAMPLE_SECS {
            let current = completed.load(Ordering::Relaxed);
            speed.store(
                ema.update(current.saturating_sub(last.0), elapsed),
                Ordering::Relaxed,
            );
            last = (current, now);
        }
        on_sample(ema.get(), now);
    }
}

pub(in crate::engine) fn spawn_speed_tracker(
    completed: Arc<AtomicU64>,
    speed: Arc<AtomicU64>,
    cancel: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        cancel
            .run_until_cancelled(sample(&completed, &speed, |_, _| {}))
            .await;
        speed.store(0, Ordering::Relaxed);
    })
}

pub(super) async fn watch(
    progress: &Progress,
    stall: Stall,
    stalled: &AtomicBool,
    transfer: &CancellationToken,
) {
    let started = Instant::now();
    let mut below_since = None;
    sample(&progress.completed, &progress.speed, |speed, now| {
        // Without a length the first bytes may be long in coming
        let is_armed = stall.lowest_speed > 0
            && (progress.total.load(Ordering::Relaxed) > 0
                || now.duration_since(started) >= stall.timeout);
        if !is_armed || speed >= stall.lowest_speed {
            below_since = None;
        } else if now.duration_since(*below_since.get_or_insert(now)) >= stall.timeout
            && !stalled.swap(true, Ordering::Relaxed)
        {
            tracing::warn!("Download stalled: {speed} B/s");
            transfer.cancel();
        }
    })
    .await;
}

pub(super) fn stall_message(stall: Stall) -> String {
    format!(
        "Download stalled: speed below {} B/s for {}s",
        stall.lowest_speed,
        stall.timeout.as_secs(),
    )
}

pub(super) async fn alongside<T>(
    main: impl std::future::Future<Output = T>,
    side: impl std::future::Future<Output = ()>,
) -> T {
    let mut main = std::pin::pin!(main);
    tokio::select! {
        biased;
        out = &mut main => out,
        () = side => main.await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn speed_tracker_publishes_the_rate_and_clears_it_on_cancel() {
        let completed = Arc::new(AtomicU64::new(0));
        let speed = Arc::new(AtomicU64::new(0));
        let cancel = CancellationToken::new();
        let handle = spawn_speed_tracker(completed.clone(), speed.clone(), cancel.clone());

        let mut seen = 0;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            completed.fetch_add(25_000, Ordering::Relaxed);
            seen = speed.load(Ordering::Relaxed);
            if seen > 0 {
                break;
            }
        }
        assert!(seen > 0, "speed stayed at zero");

        cancel.cancel();
        handle.await.unwrap();
        assert_eq!(speed.load(Ordering::Relaxed), 0);
    }
}
