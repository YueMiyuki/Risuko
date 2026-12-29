use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use risuko_util::sync::{Mutex, MutexGuard};
use tokio_util::sync::CancellationToken;

use super::{ChunkManager, VerifyJob};
use crate::hash::{hash_range, hash_ranges};
use crate::partial::{save_met, Met};

// the chunk manager and everything that touches the disk on its behalf
pub(crate) struct Store {
    chunks: Mutex<ChunkManager>,
    part_path: PathBuf,
    met_path: PathBuf,
    saving: tokio::sync::Mutex<()>,
    complete: CancellationToken,
    completed: Arc<AtomicU64>,
    cancel: CancellationToken,
}

impl Store {
    pub fn new(
        chunks: ChunkManager,
        met_path: PathBuf,
        completed: Arc<AtomicU64>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            part_path: chunks.file_path.clone(),
            chunks: Mutex::new(chunks),
            met_path,
            saving: tokio::sync::Mutex::new(()),
            complete: CancellationToken::new(),
            completed,
            cancel,
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, ChunkManager> {
        self.chunks.lock()
    }

    pub async fn completed(&self) {
        self.complete.cancelled().await;
    }

    pub fn is_complete(&self) -> bool {
        self.complete.is_cancelled()
    }

    fn publish(&self, chunks: &ChunkManager) {
        self.completed
            .store(chunks.completed_length(), Ordering::Relaxed);
        if chunks.is_complete() {
            self.complete.cancel();
        }
    }

    // false for bytes that were not asked of this peer or are already there
    pub async fn write(&self, peer: u64, offset: u64, data: Bytes) -> Result<bool, String> {
        let Some(ticket) = self.lock().begin_write(peer, offset, data.len())? else {
            return Ok(false);
        };
        let ticket = tokio::task::spawn_blocking(move || {
            risuko_util::pwrite_all(&ticket.file, ticket.offset, &data).map(|()| ticket)
        })
        .await
        .map_err(|e| format!("Write task failed: {e}"))?
        .map_err(|e| format!("Write failed: {e}"))?;
        let mut chunks = self.lock();
        let accepted = chunks.commit_write(peer, &ticket);
        self.publish(&chunks);
        Ok(accepted)
    }

    // hashes the parts that are complete and saves what changed
    pub async fn verify(&self) -> Result<(), String> {
        let mut jobs = self.lock().take_verify_jobs().into_iter();
        while let Some(job) = jobs.next() {
            let index = job.index;
            match self.hash(&job).await {
                Ok(hash) => {
                    let ok = hash == job.expected;
                    if !ok {
                        tracing::warn!("[ed2k] Part {index} failed MD4 verification");
                    }
                    let mut chunks = self.lock();
                    chunks.finish_verify(index, ok);
                    self.publish(&chunks);
                }
                Err(failure) => {
                    {
                        let mut chunks = self.lock();
                        chunks.finish_verify(index, false);
                        for skipped in jobs {
                            chunks.requeue_verify(skipped.index);
                        }
                        self.publish(&chunks);
                    }
                    self.save().await;
                    return Err(format!("Failed to hash part {index}: {failure}"));
                }
            }
        }
        self.save().await;
        Ok(())
    }

    async fn hash(&self, job: &VerifyJob) -> Result<[u8; 16], String> {
        let (path, start, end) = (self.part_path.clone(), job.start, job.end);
        tokio::task::spawn_blocking(move || {
            let file = std::fs::File::open(path)?;
            hash_range(&file, start, end, &CancellationToken::new())
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e: std::io::Error| e.to_string())
    }

    // left to the last of several running verifications, and skipped once the download stops
    async fn save(&self) {
        // asked on every packet, so peers must not queue behind a running save for nothing
        if !self.lock().has_unsaved() {
            return;
        }
        let _saving = self.saving.lock().await;
        let met = {
            let mut chunks = self.lock();
            if chunks.has_active_verify() || self.cancel.is_cancelled() {
                return;
            }
            chunks.take_dirty_met()
        };
        let Some(met) = met else {
            return;
        };
        let path = self.met_path.clone();
        match tokio::task::spawn_blocking(move || save_met(&path, &met)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!("[ed2k] could not save resume state: {e}"),
            Err(e) => tracing::warn!("[ed2k] resume state task failed: {e}"),
        }
    }

    // takes over what an earlier run verified; the progress it showed stays until then
    pub async fn restore(&self, met: Option<&Met>) -> Result<(), String> {
        if let Some(met) = met {
            self.rehash(met).await?;
        }
        self.publish(&self.lock());
        Ok(())
    }

    // rehashed because the file may have changed since
    async fn rehash(&self, met: &Met) -> Result<(), String> {
        let jobs = {
            let mut chunks = self.lock();
            if let Some(hashes) = met.decoded_hashset() {
                chunks.set_hashset(&hashes);
            }
            chunks.restore_jobs(&met.verified)
        };
        if jobs.is_empty() {
            return Ok(());
        }
        let (path, cancel) = (self.part_path.clone(), self.cancel.clone());
        let verified = tokio::task::spawn_blocking(move || {
            let Ok(file) = std::fs::File::open(path) else {
                return Vec::new();
            };
            let ranges: Vec<_> = jobs.iter().map(|job| (job.start, job.end)).collect();
            jobs.iter()
                .zip(hash_ranges(&file, &ranges, &cancel))
                .filter(|(job, hash)| matches!(hash, Ok(hash) if *hash == job.expected))
                .map(|(job, _)| job.index)
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|e| format!("Resume check failed: {e}"))?;
        let mut chunks = self.lock();
        for index in verified {
            chunks.restore_verified(index);
        }
        Ok(())
    }
}
