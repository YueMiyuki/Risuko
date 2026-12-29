use std::cell::Cell;
use std::collections::HashSet;
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use risuko_util::mark_sparse;

use super::{blocking, open, FilesystemStorage, StorageError};
use crate::file_watch::WatchedFile;

pub(super) const GROW_STEP: u64 = 64 * 1024 * 1024;
const MAX_GROW_STEP: u64 = 4 * GROW_STEP;
const SLOW_GROW_STEP: Duration = Duration::from_millis(500);

// Grows in steps so a filesystem that zero-fills can be stopped, quick steps grow for slow round trips
fn resize_in_steps(
    file: &File,
    target: u64,
    gate: &tokio::sync::RwLock<()>,
    stopped: impl Fn() -> bool,
    set_len: impl Fn(&File, u64) -> io::Result<()>,
) -> io::Result<()> {
    let before = file.metadata()?.len();
    let mut step = GROW_STEP;
    let mut reached = 0;
    loop {
        let _shared = gate.blocking_read();
        // Never behind the last step, a filesystem with cached sizes would loop for ever
        let current = file.metadata()?.len().max(reached);
        if current == target || stopped() {
            return Ok(());
        }
        let next = target.min(current.saturating_add(step));
        let started = Instant::now();
        if let Err(error) = set_len(file, next) {
            // Without sparse files the finished steps would leave the drive full
            let _ = set_len(file, before);
            return Err(error);
        }
        if next == target {
            return Ok(());
        }
        reached = next;
        step = if started.elapsed() < SLOW_GROW_STEP {
            (step * 2).min(MAX_GROW_STEP)
        } else {
            GROW_STEP
        };
    }
}

struct Item {
    idx: usize,
    path: PathBuf,
    length: u64,
    executable: bool,
}

impl FilesystemStorage {
    #[cfg(test)]
    pub async fn preallocate(&self) -> Result<(), StorageError> {
        self.preallocate_selected(None, false, || false)
            .await
            .map(drop)
    }

    // Aborting the task that prepares does not stop its blocking job, this does
    pub async fn stop_preparing(&self) {
        self.prepare_epoch.fetch_add(1, Ordering::SeqCst);
        drop(self.io_gate.write().await);
        drop(self.prepare_gate.lock().await);
    }

    // Creates the files at their full length, false when it was stopped before the end
    pub async fn preallocate_selected(
        &self,
        selected: Option<&HashSet<usize>>,
        only_empty: bool,
        paused: impl Fn() -> bool + Send + 'static,
    ) -> Result<bool, StorageError> {
        if self.keep_files {
            return Ok(true);
        }
        let items: Vec<Item> = self
            .layout
            .files()
            .iter()
            .enumerate()
            .filter(|(_, f)| !f.padding && (!only_empty || f.length == 0))
            .filter(|(idx, _)| selected.is_none_or(|set| set.contains(idx)))
            .map(|(idx, f)| Item {
                idx,
                path: f.path.clone(),
                length: f.length,
                executable: f.executable,
            })
            .collect();
        if items.is_empty() {
            return Ok(true);
        }
        let root = self.layout.root().to_path_buf();
        let ownership = self.ownership.clone();
        let shadowed = self.shadowed.clone();
        let gate = self.io_gate.clone();
        let prepare_gate = self.prepare_gate.clone();
        let epoch = self.prepare_epoch.clone();
        let watch = self.watch.clone();
        let started = epoch.load(Ordering::SeqCst);
        let prepare = move || -> io::Result<bool> {
            let _prepare = prepare_gate.blocking_lock();
            // Remembered, a resume right after a stop must not make the rest look prepared
            let interrupted = Cell::new(false);
            let stopped = || {
                let stop = paused() || epoch.load(Ordering::SeqCst) != started;
                interrupted.set(interrupted.get() || stop);
                stop
            };
            #[cfg(test)]
            super::test_hooks::hold_preparation(&root, &stopped);
            for item in items {
                // Shared with writes, so a selection change cannot land inside a step
                let shared = gate.blocking_read();
                if stopped() {
                    break;
                }
                if shadowed.lock().get(item.idx) == Some(&true) {
                    continue;
                }
                let file = ownership.open_for_writing(&root, &item.path, item.idx)?;
                mark_sparse(&file);
                let file = WatchedFile::new(file, item.idx, &watch);
                drop(shared);
                if file.metadata()?.len() != item.length {
                    file.write(|file| {
                        resize_in_steps(file, item.length, &gate, stopped, File::set_len)
                    })?;
                }
                if item.executable && item.length == 0 && !stopped() {
                    if let Err(e) = open::set_executable(&item.path) {
                        tracing::debug!("could not mark {} executable: {e}", item.path.display());
                    }
                }
            }
            Ok(!interrupted.get())
        };
        Ok(blocking(prepare).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_does_not_fit_gives_its_space_back() {
        let file = tempfile::tempfile().unwrap();
        file.set_len(5).unwrap();
        let drive_with_room_for = |room: u64| {
            move |file: &File, len: u64| match len <= room {
                true => file.set_len(len),
                false => Err(io::ErrorKind::StorageFull.into()),
            }
        };
        let gate = tokio::sync::RwLock::new(());
        let set_len = drive_with_room_for(4 * GROW_STEP);
        let result = resize_in_steps(&file, 9 * GROW_STEP, &gate, || false, set_len);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::StorageFull);
        assert_eq!(file.metadata().unwrap().len(), 5);
    }
}
