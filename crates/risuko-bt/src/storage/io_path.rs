use std::io;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use bytes::Bytes;
use risuko_util::sync::Mutex;
use risuko_util::{mark_sparse, pread_exact, pwrite_all, sync_data};
use tokio::task;

use super::handles::{HandlePool, Key, Owner};
use super::{blocking, holes, open, FilesystemStorage, StorageError, KEPT_FILES_CHANGED};
use crate::file_watch::WatchedFile;
use crate::read_cache;

// A piece over very many tiny files is taken in groups so it cannot run out of descriptors
pub(super) const MAX_SPANS_PER_JOB: usize = 32;
pub(super) const SYNC_JOBS: usize = 32;

#[derive(Clone)]
struct Span {
    file: usize,
    offset: u64,
    at: Range<usize>,
}

struct Job {
    file: Arc<WatchedFile>,
    offset: u64,
    at: Range<usize>,
}

fn read_jobs(jobs: &[Job], buf: &mut [u8]) -> io::Result<()> {
    for job in jobs {
        pread_exact(&job.file, job.offset, &mut buf[job.at.clone()])?;
    }
    Ok(())
}

// `resize` fills byte by byte in the release build, which is optimized for size
fn at_least(buf: Vec<u8>, len: usize) -> Vec<u8> {
    if buf.len() < len {
        vec![0; len]
    } else {
        buf
    }
}

// What a write leaves to be done, run where the write runs so a dropped caller cannot skip it
pub(super) struct AfterWrite {
    pool: Arc<HandlePool>,
    owner: Arc<Owner>,
    targets: Vec<(Key, PathBuf, Arc<WatchedFile>)>,
}

impl AfterWrite {
    pub(super) fn run(self) {
        // Closed while it was written, so a flush in between has not covered this write
        for (key, path, file) in self.targets {
            if !self.pool.holds(key, &file) {
                self.owner.unsynced.lock().insert(path);
            }
        }
        self.owner.is_dirty.store(true, Ordering::Relaxed);
    }
}

enum Unsynced {
    Open(Arc<WatchedFile>),
    Closed(PathBuf),
}

fn sync_path(path: &std::path::Path) -> io::Result<()> {
    match open::options().write(true).open(path) {
        Ok(file) => sync_data(&file),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub(super) async fn in_blocking_jobs<T: Send + 'static>(
    items: Vec<T>,
    jobs: usize,
    run: impl Fn(T) -> io::Result<()> + Send + Sync + 'static,
) -> io::Result<()> {
    let jobs = jobs.min(items.len());
    let queue = Arc::new(Mutex::new(items.into_iter()));
    let run = Arc::new(run);
    let joins: Vec<_> = (0..jobs)
        .map(|_| {
            let queue = Arc::clone(&queue);
            let run = Arc::clone(&run);
            task::spawn_blocking(move || {
                let mut first = Ok(());
                loop {
                    let next = queue.lock().next();
                    let Some(item) = next else {
                        return first;
                    };
                    first = first.and(run(item));
                }
            })
        })
        .collect();
    let mut first = Ok(());
    for join in joins {
        let result = join.await.map_err(io::Error::other);
        first = first.and(result.and_then(|r| r));
    }
    first
}

pub(super) async fn drop_files(files: Vec<Arc<WatchedFile>>) {
    if files.iter().any(|file| file.needs_drop_io()) {
        let _ = task::spawn_blocking(move || drop(files)).await;
    }
}

fn is_all_zero(data: &[u8]) -> bool {
    data.split_first()
        .is_some_and(|(first, rest)| *first == 0 && *rest == data[..rest.len()])
}

impl FilesystemStorage {
    // The data spans of a range and the places in its buffer that are padding
    fn spans(
        &self,
        offset: u64,
        len: usize,
    ) -> Result<(Vec<Span>, Vec<Range<usize>>), StorageError> {
        let total = self.layout.total_length();
        if offset.checked_add(len as u64).is_none_or(|end| end > total) {
            return Err(StorageError::OutOfRange { offset, total });
        }
        let mut data = Vec::new();
        let mut padding = Vec::new();
        let mut cursor = 0usize;
        for span in self.layout.spans_for(offset, len as u64) {
            let at = cursor..cursor + span.len as usize;
            cursor = at.end;
            if self.layout.files()[span.file_index].padding {
                padding.push(at);
            } else {
                data.push(Span {
                    file: span.file_index,
                    offset: span.file_offset,
                    at,
                });
            }
        }
        Ok((data, padding))
    }

    pub(super) async fn real_handle(
        &self,
        idx: usize,
        write: bool,
    ) -> Result<Arc<WatchedFile>, StorageError> {
        if write && self.keep_files {
            return Err(StorageError::Io(io::Error::other(KEPT_FILES_CHANGED)));
        }
        self.cached_handle(idx, false, self.layout.files()[idx].path.clone(), write)
            .await
    }

    // The part file of an unselected file, else the file itself
    async fn span_handle(
        &self,
        idx: usize,
        write: bool,
    ) -> Result<(Key, PathBuf, Arc<WatchedFile>), StorageError> {
        match self.part_path(idx).filter(|_| self.is_shadowed(idx)) {
            Some(path) => {
                let file = self.cached_handle(idx, true, path.clone(), write).await?;
                Ok((self.key(idx, true), path, file))
            }
            None => {
                let file = self.real_handle(idx, write).await?;
                let path = self.layout.files()[idx].path.clone();
                Ok((self.key(idx, false), path, file))
            }
        }
    }

    async fn cached_handle(
        &self,
        idx: usize,
        is_part: bool,
        path: PathBuf,
        write: bool,
    ) -> Result<Arc<WatchedFile>, StorageError> {
        let key = self.key(idx, is_part);
        if let Some(open) = self.pool.get(key, write) {
            return Ok(open);
        }
        let root = self.layout.root().to_path_buf();
        // Part files are ours alone
        let ownership = match is_part {
            true => open::Ownership {
                allow_existing: true,
                files: Arc::default(),
            },
            false => self.ownership.clone(),
        };
        let watch = Arc::clone(&self.watch);
        let opened_path = path.clone();
        let file = blocking(move || {
            let file = if write {
                let file = ownership.open_for_writing(&root, &opened_path, idx)?;
                if file.metadata().is_ok_and(|m| m.len() == 0) {
                    mark_sparse(&file);
                }
                file
            } else {
                ownership.open_for_reading(&root, &opened_path, idx)?
            };
            Ok(WatchedFile::new(file, idx, &watch))
        })
        .await?;
        let (file, closed) = self.pool.insert(&self.owner, key, path, file, write);
        drop_files(closed).await;
        Ok(file)
    }

    async fn open_spans(
        &self,
        spans: &[Span],
        write: bool,
    ) -> Result<(Vec<Job>, AfterWrite), StorageError> {
        let mut jobs = Vec::with_capacity(spans.len());
        let mut targets = Vec::new();
        for span in spans {
            let (key, path, file) = self.span_handle(span.file, write).await?;
            if write {
                targets.push((key, path, Arc::clone(&file)));
            }
            jobs.push(Job {
                file,
                offset: span.offset,
                at: span.at.clone(),
            });
        }
        Ok((jobs, self.after_write(targets)))
    }

    pub(super) fn after_write(&self, targets: Vec<(Key, PathBuf, Arc<WatchedFile>)>) -> AfterWrite {
        AfterWrite {
            pool: Arc::clone(&self.pool),
            owner: Arc::clone(&self.owner),
            targets,
        }
    }

    pub async fn write_at_owned(&self, offset: u64, buf: Bytes) -> Result<(), StorageError> {
        let (spans, _) = self.spans(offset, buf.len())?;
        let mut shared = Arc::clone(&self.io_gate).read_owned().await;
        for group in spans.chunks(MAX_SPANS_PER_JOB) {
            let (jobs, after) = self.open_spans(group, true).await?;
            self.owner.is_dirty.store(true, Ordering::Relaxed);
            #[cfg(test)]
            self.hooks.pause_at_write_hold().await;
            let buf = buf.clone();
            let owner = self.owner.id;
            let (result, gate) = task::spawn_blocking(move || {
                let result = jobs.iter().try_for_each(|job| {
                    let part = &buf[job.at.clone()];
                    job.file.write(|file| pwrite_all(file, job.offset, part))
                });
                after.run();
                read_cache::shared().invalidate(owner, offset, buf.len() as u64);
                (result, shared)
            })
            .await
            .map_err(io::Error::other)?;
            shared = gate;
            result?;
        }
        Ok(())
    }

    // Reads the range into `buf`, `finish` gets the last group of files and runs on the same thread
    async fn read_spans<T: Send + 'static>(
        &self,
        spans: &[Span],
        len: usize,
        mut buf: Vec<u8>,
        finish: impl FnOnce(&[Job], Vec<u8>) -> io::Result<T> + Send + 'static,
    ) -> Result<T, StorageError> {
        let _shared = self.io_gate.read().await;
        let mut groups = spans.chunks(MAX_SPANS_PER_JOB);
        let last = groups.next_back().unwrap_or_default();
        for group in groups {
            let (jobs, _) = self.open_spans(group, false).await?;
            buf = blocking(move || {
                buf = at_least(buf, len);
                read_jobs(&jobs, &mut buf)?;
                Ok(buf)
            })
            .await?;
        }
        let (jobs, _) = self.open_spans(last, false).await?;
        Ok(blocking(move || finish(&jobs, buf)).await?)
    }

    pub async fn read_owned(&self, offset: u64, len: usize) -> Result<Vec<u8>, StorageError> {
        let (spans, _) = self.spans(offset, len)?;
        self.read_spans(&spans, len, Vec::new(), move |jobs, buf| {
            let mut buf = at_least(buf, len);
            read_jobs(jobs, &mut buf)?;
            Ok(buf)
        })
        .await
    }

    // Fills `buf` and says whether it passed, a range that was never written is not read
    pub async fn read_and_verify<F>(
        &self,
        offset: u64,
        len: usize,
        buf: Vec<u8>,
        skip_holes: bool,
        verify: F,
    ) -> Result<(bool, Vec<u8>), StorageError>
    where
        F: FnOnce(&[u8]) -> bool + Send + 'static,
    {
        let (spans, padding) = self.spans(offset, len)?;
        // A piece over too many files for one job is always read
        let skip_holes = skip_holes && (1..=MAX_SPANS_PER_JOB).contains(&spans.len());
        self.read_spans(&spans, len, buf, move |jobs, mut buf| {
            let is_unwritten = |job: &Job| holes::is_hole(&job.file, job.offset, job.at.len());
            if skip_holes && jobs.iter().all(is_unwritten) {
                return Ok((false, buf));
            }
            buf = at_least(buf, len);
            for at in padding {
                buf[at].fill(0);
            }
            read_jobs(jobs, &mut buf)?;
            let passed = !(skip_holes && is_all_zero(&buf[..len])) && verify(&buf[..len]);
            Ok((passed, buf))
        })
        .await
    }

    pub async fn read_block_cached(
        &self,
        ext_start: u64,
        ext_len: usize,
        offset: u64,
        len: usize,
    ) -> Result<Bytes, StorageError> {
        let cache = read_cache::shared();
        if !cache.admits(ext_len) {
            return self.read_owned(offset, len).await.map(Bytes::from);
        }
        let block = (offset - ext_start) as usize;
        let extent = cache
            .get(self.owner.id, ext_start, ext_len, || {
                #[cfg(test)]
                self.hooks.loads.fetch_add(1, Ordering::Relaxed);
                self.read_owned(ext_start, ext_len)
            })
            .await?;
        Ok(extent.slice(block..block + len))
    }

    pub async fn sync_written(&self) -> Result<(), StorageError> {
        if !self.owner.is_dirty.swap(false, Ordering::Relaxed) {
            return Ok(());
        }
        let open = self.pool.writable(self.owner.id);
        self.sync_all(open).await
    }

    pub async fn close_handles(&self) -> Result<(), StorageError> {
        let open: Vec<_> = self
            .pool
            .take_all(self.owner.id)
            .into_iter()
            .filter_map(|(file, is_writable)| is_writable.then_some(file))
            .collect();
        #[cfg(test)]
        if self.sync_fails_in_test() {
            return self.sync_all(open).await;
        }
        if open.is_empty() && self.owner.unsynced.lock().is_empty() {
            return Ok(());
        }
        if !self.owner.is_dirty.swap(false, Ordering::Relaxed) {
            drop_files(open).await;
            return Ok(());
        }
        self.sync_all(open).await
    }

    async fn sync_all(&self, open: Vec<Arc<WatchedFile>>) -> Result<(), StorageError> {
        let closed = std::mem::take(&mut *self.owner.unsynced.lock());
        #[cfg(test)]
        if self.sync_fails_in_test() {
            self.owner.is_dirty.store(true, Ordering::Relaxed);
            self.remember_failed_flush();
            return Err(StorageError::Io(io::Error::other("injected sync failure")));
        }
        let targets: Vec<Unsynced> = open
            .into_iter()
            .map(Unsynced::Open)
            .chain(closed.into_iter().map(Unsynced::Closed))
            .collect();
        let synced = in_blocking_jobs(targets, SYNC_JOBS, |target| match target {
            Unsynced::Open(file) => file.flush(),
            Unsynced::Closed(path) => sync_path(&path),
        })
        .await;
        if synced.is_err() {
            self.owner.is_dirty.store(true, Ordering::Relaxed);
            self.remember_failed_flush();
        }
        Ok(synced?)
    }
}
