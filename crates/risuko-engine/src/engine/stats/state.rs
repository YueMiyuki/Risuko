use std::collections::BTreeSet;

use serde::Deserialize;

use super::files::{
    day_of, day_range, part_key, part_of, read_speed, recent_parts, StoredIndex, Writes, LIVE_KEY,
    MAIN_KEY,
};
use super::store::{merge_bucket, DownloadStatsStore, Speed, SPEED_RETENTION_SECS, STATS_VERSION};
use crate::traits::{keep_unreadable_copy, StorageBackend};

#[derive(Default)]
pub(super) struct State {
    pub(super) store: DownloadStatsStore,
    pub(super) speed_parts: BTreeSet<i64>,
    pub(super) dirty_parts: BTreeSet<i64>,
    pub(super) live_day: Option<i64>,
    pub(super) wipe_live: bool,
    // Files that could not be read yet. Each is read again before it would be overwritten
    is_main_unread: bool,
    unread_parts: BTreeSet<i64>,
    unread_live: Option<bool>,
}

impl State {
    pub(super) fn reset(&mut self, stored_parts: Vec<i64>) {
        let mut dirty_parts = std::mem::take(&mut self.dirty_parts);
        dirty_parts.extend(std::mem::take(&mut self.speed_parts));
        dirty_parts.extend(stored_parts);
        *self = Self {
            speed_parts: dirty_parts.clone(),
            dirty_parts,
            wipe_live: true,
            ..Self::default()
        };
    }

    fn add_part(&mut self, part: i64, read: Result<Option<Speed>, String>) {
        match read {
            Ok(Some(buckets)) => {
                if !buckets.is_empty() {
                    self.speed_parts.insert(part);
                }
                for (minute, bucket) in buckets {
                    merge_bucket(&mut self.store.speed, minute, bucket);
                }
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!("Skipping stats partition {}: {e}", part_key(part));
                self.speed_parts.insert(part);
                self.unread_parts.insert(part);
            }
        }
    }

    pub(super) fn prune_speed(&mut self, now: i64) {
        let cutoff = now.saturating_sub(SPEED_RETENTION_SECS);
        while let Some(entry) = self.store.speed.first_entry() {
            if *entry.key() >= cutoff {
                break;
            }
            self.dirty_parts.insert(part_of(*entry.key()));
            entry.remove();
        }
        let cutoff_part = part_of(cutoff);
        self.dirty_parts
            .extend(self.speed_parts.range(..cutoff_part).copied());
        self.unread_parts.retain(|&part| part >= cutoff_part);
        if self.live_day.is_some_and(|day| day < day_of(cutoff)) {
            self.live_day = None;
            self.wipe_live = true;
        }
    }
}

// Everything here blocks on the disk. Only one caller at a time changes the state, and no lock
// on it is held while a file is read or written
pub(super) struct Shared {
    pub(super) storage: std::sync::Arc<dyn StorageBackend>,
    pub(super) state: risuko_util::sync::Mutex<State>,
}

impl Shared {
    pub(super) fn load(&self, now: i64) -> Result<(), String> {
        let value = self.storage.load(MAIN_KEY).inspect_err(|_| {
            self.state.lock().is_main_unread = true;
        })?;
        self.state.lock().is_main_unread = false;
        let Some(value) = value else {
            self.load_without_main(now);
            return Ok(());
        };
        let data = value.get("data").unwrap_or(&value);
        let parsed = DownloadStatsStore::deserialize(data)
            .and_then(|store| Ok((store, StoredIndex::deserialize(data)?)));
        let (mut store, index) = parsed.map_err(|e| {
            keep_unreadable_copy(self.storage.as_ref(), MAIN_KEY, &value);
            self.load_without_main(now);
            format!("Failed to parse stats data: {e}")
        })?;
        store.version = STATS_VERSION;

        // Version 1 and older builds keep the speed history in the main record
        let inline: BTreeSet<i64> = store.speed.keys().map(|&minute| part_of(minute)).collect();
        let is_listed = inline.is_empty();
        let parts: Vec<i64> = if is_listed {
            index.speed_parts
        } else {
            recent_parts(now).collect()
        };
        let mut next = State {
            store,
            dirty_parts: inline,
            unread_live: Some(index.speed_live),
            ..State::default()
        };
        for part in parts {
            let read = read_speed(self.storage.as_ref(), &part_key(part));
            if is_listed && matches!(read, Ok(None)) {
                tracing::warn!("Stats partition {} is missing", part_key(part));
            }
            next.add_part(part, read);
        }
        *self.state.lock() = next;

        let is_part_recovered = self.absorb_live(false);
        if is_part_recovered || !self.state.lock().dirty_parts.is_empty() {
            self.absorb_parts();
            if let Err(e) = self.flush() {
                tracing::warn!("Failed to save download stats in partitions: {e}");
            }
        }
        Ok(())
    }

    // The speed history has its own files and outlives a lost or damaged main record
    fn load_without_main(&self, now: i64) {
        let mut next = State {
            unread_live: Some(true),
            ..State::default()
        };
        for part in recent_parts(now) {
            let read = read_speed(self.storage.as_ref(), &part_key(part));
            next.add_part(part, read);
        }
        *self.state.lock() = next;
        self.absorb_live(false);
    }

    // Before anything is recorded: a main record that was busy at start must not be overwritten
    pub(super) fn ensure_loaded(&self, now: i64) -> Result<(), String> {
        let is_main_unread = self.state.lock().is_main_unread;
        if is_main_unread {
            self.load(now)?;
        }
        Ok(())
    }

    // The next write replaces the live file, so `is_last_chance` gives up on a failing read;
    // returns whether this brought in a partition the main record did not list
    pub(super) fn absorb_live(&self, is_last_chance: bool) -> bool {
        let Some(is_listed) = self.state.lock().unread_live else {
            return false;
        };
        let live = match read_speed(self.storage.as_ref(), LIVE_KEY) {
            Ok(live) => live.unwrap_or_default(),
            Err(e) => {
                tracing::warn!("Skipping stats key {LIVE_KEY}: {e}");
                if is_last_chance {
                    self.state.lock().unread_live = None;
                }
                return false;
            }
        };

        let missing_part = {
            let mut state = self.state.lock();
            state.unread_live = None;
            // An older build drops the flag, so a partition sharing a minute also counts
            let speed = &state.store.speed;
            if !is_listed && !live.keys().any(|minute| speed.contains_key(minute)) {
                return false;
            }
            state.live_day = live.keys().next_back().map(|&minute| day_of(minute));
            // The main record lags the live day's partition after an interrupted save
            state
                .live_day
                .map(|day| part_of(day_range(day).start))
                .filter(|part| !state.speed_parts.contains(part))
        };
        let read = missing_part.map(|part| {
            let read = read_speed(self.storage.as_ref(), &part_key(part));
            (part, read)
        });

        let mut state = self.state.lock();
        let mut is_part_recovered = false;
        if let Some((part, read)) = read {
            state.add_part(part, read);
            is_part_recovered = state.speed_parts.contains(&part);
        }
        for (minute, bucket) in live {
            merge_bucket(&mut state.store.speed, minute, bucket);
        }
        is_part_recovered
    }

    // Writing a partition that could not be read at start would drop the days it holds;
    // returns whether anything came in
    pub(super) fn absorb_parts(&self) -> bool {
        let parts: Vec<i64> = {
            let mut state = self.state.lock();
            let parts: Vec<i64> = (&state.dirty_parts & &state.unread_parts)
                .into_iter()
                .collect();
            for part in &parts {
                state.unread_parts.remove(part);
            }
            parts
        };
        let mut has_read = false;
        for part in parts {
            match read_speed(self.storage.as_ref(), &part_key(part)) {
                Ok(buckets) => {
                    let mut state = self.state.lock();
                    for (minute, bucket) in buckets.unwrap_or_default() {
                        merge_bucket(&mut state.store.speed, minute, bucket);
                        has_read = true;
                    }
                }
                Err(e) => tracing::warn!("Replacing unreadable stats partition {part}: {e}"),
            }
        }
        has_read
    }

    pub(super) fn flush(&self) -> Result<(), String> {
        let writes = Writes::take(&mut self.state.lock())?;
        writes.write(self.storage.as_ref()).map_err(|unsaved| {
            let mut state = self.state.lock();
            state.dirty_parts.extend(unsaved.parts);
            if unsaved.had_live && state.live_day.is_none() {
                state.wipe_live = true;
            }
            unsaved.error
        })
    }
}
