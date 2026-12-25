use std::sync::Arc;

use serde_json::Value;

use crate::traits::StorageBackend;

mod files;
mod state;
mod store;
#[cfg(test)]
mod tests;
mod view;

pub use store::{
    DownloadStatsMinuteInput, DownloadStatsStore, DownloadStatsTaskInput, SpeedAggregate,
    SpeedMinuteBucket, TaskBaseline, SPEED_RETENTION_SECS,
};
pub use view::{
    DownloadStatsQuery, DownloadStatsView, MonthlyProtocolTotal, ProtocolSpeedPoint, ProtocolTotal,
    SpeedPoint,
};

use files::{day_of, day_range, part_of, parts_holding_data};
use state::Shared;
use store::SPEED_DAY_SECS;

pub struct DownloadStatsManager {
    shared: Arc<Shared>,
    // Held by whoever changes the statistics, until the change is on disk
    writer: Arc<tokio::sync::Mutex<()>>,
}

impl DownloadStatsManager {
    pub fn new(storage: Arc<dyn StorageBackend>) -> Self {
        Self {
            shared: Arc::new(Shared {
                storage,
                state: Default::default(),
            }),
            writer: Arc::default(),
        }
    }

    pub fn load(&self) -> Result<(), String> {
        self.load_at(current_secs())
    }

    fn load_at(&self, now: i64) -> Result<(), String> {
        self.write_now(|shared| shared.load(now))
    }

    pub async fn record_minute(&self, input: DownloadStatsMinuteInput) -> Result<(), String> {
        if input.tasks.is_empty() {
            return Ok(());
        }
        self.write(move |shared| {
            let minute = input.minute - input.minute.rem_euclid(60);
            shared.ensure_loaded(minute)?;
            shared.absorb_live(true);
            {
                let mut state = shared.state.lock();
                state.store.record(minute, &input.month, input.tasks);
                let day = day_of(minute);
                if state.live_day != Some(day) {
                    let previous = state.live_day.replace(day);
                    let days = previous.into_iter().chain([day]);
                    state
                        .dirty_parts
                        .extend(days.map(|day| part_of(day_range(day).start)));
                    state.prune_speed(minute);
                }
            }
            if shared.absorb_parts() {
                shared.state.lock().prune_speed(minute);
            }
            shared.flush()
        })
        .await
    }

    pub async fn query(&self, query: DownloadStatsQuery) -> Result<DownloadStatsView, String> {
        view::build_view(&self.shared.state.lock().store, &query)
    }

    pub async fn with_store<R>(&self, read: impl FnOnce(&DownloadStatsStore) -> R) -> R {
        read(&self.shared.state.lock().store)
    }

    // Returns whether the statistics changed
    pub async fn merge(&self, value: Value) -> Result<bool, String> {
        let data = value.get("data").cloned().unwrap_or(value);
        let mut incoming: DownloadStatsStore =
            serde_json::from_value(data).map_err(|e| format!("Failed to parse stats data: {e}"))?;
        self.write(move |shared| {
            let now = current_secs();
            shared.ensure_loaded(now)?;
            shared.absorb_live(true);
            // A device whose clock runs ahead must not push this one's history out
            incoming
                .speed
                .split_off(&now.saturating_add(SPEED_DAY_SECS));
            let (is_changed, newest) = {
                let mut state = shared.state.lock();
                let newest = state
                    .store
                    .speed
                    .keys()
                    .next_back()
                    .max(incoming.speed.keys().next_back())
                    .map(|&minute| minute.min(now));
                if let Some(newest) = newest {
                    // Expired minutes would be inserted and pruned again on every merge
                    incoming.speed = incoming
                        .speed
                        .split_off(&newest.saturating_sub(SPEED_RETENTION_SECS));
                }
                let (is_changed, minutes) = state.store.merge(incoming);
                state.dirty_parts.extend(minutes.into_iter().map(part_of));
                if let Some(newest) = newest {
                    state.prune_speed(newest);
                }
                (is_changed, newest)
            };
            if shared.absorb_parts() {
                if let Some(newest) = newest {
                    shared.state.lock().prune_speed(newest);
                }
            }
            let has_pending = {
                let state = shared.state.lock();
                !state.dirty_parts.is_empty() || state.wipe_live
            };
            if !is_changed && !has_pending {
                return Ok(false);
            }
            shared.flush()?;
            Ok(is_changed)
        })
        .await
    }

    pub async fn clear(&self) -> Result<(), String> {
        let now = current_secs();
        self.write(move |shared| clear(shared, now)).await
    }

    pub fn clear_sync(&self) -> Result<(), String> {
        self.write_now(|shared| clear(shared, current_secs()))
    }

    // The guard moves along, so a caller that is cancelled cannot let two writes overlap
    async fn write<R: Send + 'static>(
        &self,
        change: impl FnOnce(&Shared) -> Result<R, String> + Send + 'static,
    ) -> Result<R, String> {
        let writer = self.writer.clone().lock_owned().await;
        let shared = self.shared.clone();
        tokio::task::spawn_blocking(move || {
            let result = change(&shared);
            drop(writer);
            result
        })
        .await
        .map_err(|e| format!("Failed to update download stats: {e}"))?
    }

    fn write_now<R>(&self, change: impl FnOnce(&Shared) -> Result<R, String>) -> Result<R, String> {
        let _writer = self
            .writer
            .try_lock()
            .map_err(|_| "stats store busy".to_string())?;
        change(&self.shared)
    }
}

fn clear(shared: &Shared, now: i64) -> Result<(), String> {
    let stored_parts = parts_holding_data(shared.storage.as_ref(), now);
    shared.state.lock().reset(stored_parts);
    shared.flush()
}

fn current_secs() -> i64 {
    i64::try_from(crate::engine::util::now_secs()).unwrap_or(i64::MAX)
}
