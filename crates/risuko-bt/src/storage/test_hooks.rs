use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use risuko_util::sync::Mutex;

use super::FilesystemStorage;

pub(crate) static FAIL_SYNC_UNDER: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
pub(crate) static HOLD_PREPARE_UNDER: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

#[derive(Clone, Default)]
pub(crate) struct WriteHold {
    pub(crate) reached: Arc<tokio::sync::Notify>,
    pub(crate) release: Arc<tokio::sync::Notify>,
}

#[derive(Default)]
pub(super) struct Hooks {
    write_hold: Mutex<Option<WriteHold>>,
    pub(super) fail_promote: AtomicBool,
    pub(super) loads: AtomicU64,
}

impl Hooks {
    pub(super) async fn pause_at_write_hold(&self) {
        let hold = self.write_hold.lock().take();
        if let Some(hold) = hold {
            hold.reached.notify_one();
            hold.release.notified().await;
        }
    }

    pub(super) fn takes_promote_failure(&self) -> bool {
        self.fail_promote.swap(false, Ordering::Relaxed)
    }
}

// Bounded so a failing test cannot leave the blocking thread spinning
pub(super) fn hold_preparation(root: &Path, stopped: &impl Fn() -> bool) {
    for _ in 0..2000 {
        let held = HOLD_PREPARE_UNDER
            .lock()
            .iter()
            .any(|dir| root.starts_with(dir));
        if stopped() || !held {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

impl FilesystemStorage {
    pub(crate) fn hold_next_write(&self) -> WriteHold {
        let hold = WriteHold::default();
        *self.hooks.write_hold.lock() = Some(hold.clone());
        hold
    }

    pub(crate) fn read_cache_loads(&self) -> u64 {
        self.hooks.loads.load(Ordering::Relaxed)
    }

    pub(super) fn sync_fails_in_test(&self) -> bool {
        let Some(first) = self.layout.files().first() else {
            return false;
        };
        FAIL_SYNC_UNDER
            .lock()
            .iter()
            .any(|dir| first.path.starts_with(dir))
    }

    pub(crate) async fn write_at(
        &self,
        offset: u64,
        buf: &[u8],
    ) -> Result<(), super::StorageError> {
        self.write_at_owned(offset, bytes::Bytes::copy_from_slice(buf))
            .await
    }

    pub(crate) async fn read_at(
        &self,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<(), super::StorageError> {
        let data = self.read_owned(offset, buf.len()).await?;
        buf.copy_from_slice(&data);
        Ok(())
    }
}
