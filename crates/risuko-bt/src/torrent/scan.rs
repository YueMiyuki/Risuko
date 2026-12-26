use super::*;

pub(super) async fn recv_scan_batch(rx: &mut Option<mpsc::Receiver<Vec<u32>>>) -> Option<Vec<u32>> {
    match rx {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

pub(super) static SCAN_BUDGET: Semaphore = Semaphore::const_new(MAX_SCAN_BYTES);
static SCAN_POOL: Mutex<ScanPool> = Mutex::new(ScanPool {
    running: 0,
    bufs: Vec::new(),
});

struct ScanPool {
    running: usize,
    bufs: Vec<Vec<u8>>,
}

struct RunningScan;

impl RunningScan {
    fn start() -> Self {
        SCAN_POOL.lock().running += 1;
        Self
    }
}

impl Drop for RunningScan {
    fn drop(&mut self) {
        let mut pool = SCAN_POOL.lock();
        pool.running -= 1;
        if pool.running == 0 {
            pool.bufs = Vec::new();
        }
    }
}

fn take_scan_buf(len: usize) -> Vec<u8> {
    let mut pool = SCAN_POOL.lock();
    if let Some(i) = pool.bufs.iter().position(|buf| buf.len() == len) {
        return pool.bufs.swap_remove(i);
    }
    // Idle buffers of other sizes stay only while they fit in the unused budget
    let unused = SCAN_BUDGET.available_permits();
    while pool.bufs.iter().map(Vec::len).sum::<usize>() > unused {
        pool.bufs.pop();
    }
    drop(pool);
    vec![0u8; len]
}

fn zero_sha1(len: usize) -> Id20 {
    let zeros = [0u8; 16 * 1024];
    let mut hash = Sha1::new();
    let mut left = len;
    while left > 0 {
        let n = left.min(zeros.len());
        hash.update(&zeros[..n]);
        left -= n;
    }
    Id20(hash.finalize().into())
}

#[expect(clippy::too_many_arguments, reason = "each argument is separate state")]
pub(super) async fn scan_existing_pieces(
    budget: &'static Semaphore,
    verifier: &PieceVerifier,
    storage: &Arc<FilesystemStorage>,
    lengths: &Lengths,
    known: &[u32],
    mut hold: watch::Receiver<bool>,
    stats: &Mutex<TorrentStats>,
    found: mpsc::Sender<Vec<u32>>,
) {
    use tokio::task::JoinSet;
    const MAX_BATCH: usize = 64;
    const BATCH_INTERVAL: Duration = Duration::from_millis(250);
    const BUDGET_WAIT: Duration = Duration::from_secs(3);
    let total = lengths.total_pieces();
    if total == 0 {
        return;
    }
    let length_of = |i: u32| {
        lengths
            .validate_piece(i)
            .map(|vpi| lengths.piece_length_of(vpi) as usize)
            .unwrap_or(0)
    };
    let plen_hint = length_of(0).max(1);
    let last_len = length_of(total - 1);
    let zero_hashes =
        tokio::task::spawn_blocking(move || (zero_sha1(plen_hint), zero_sha1(last_len)))
            .await
            .ok();
    let concurrency = (MAX_SCAN_BYTES / plen_hint).clamp(1, 16);
    let mut read: u64 = known.iter().map(|&i| length_of(i) as u64).sum();
    stats.lock().file_scan = FileScan::Reading(read);
    let mut set: JoinSet<(u32, bool)> = JoinSet::new();
    let mut next: u32 = 0;
    let mut batch: Vec<u32> = Vec::new();
    let mut last_flush = Instant::now();
    let mut running = RunningScan::start();
    let mut starved = false;
    loop {
        while next < total && set.len() < concurrency && !*hold.borrow() {
            let i = next;
            let unknown = known.binary_search(&i).is_err();
            let Some(vpi) = lengths.validate_piece(i).ok().filter(|_| unknown) else {
                next += 1;
                continue;
            };
            let plen = lengths.piece_length_of(vpi) as usize;
            let offset = lengths.piece_offset(vpi);
            // A piece over the whole budget takes all of it and runs alone
            let share = budget.acquire_many(plen.min(MAX_SCAN_BYTES) as u32);
            let wait = if starved { Duration::ZERO } else { BUDGET_WAIT };
            let permit = tokio::time::timeout(wait, share).await.ok();
            // Reads stuck on a hung share must not stop the checks of other torrents
            starved = permit.is_none();
            if *hold.borrow() || (starved && !set.is_empty()) {
                break;
            }
            next += 1;
            let skip_holes = zero_hashes.is_some_and(|(full, last)| {
                let zeros = if plen == plen_hint { full } else { last };
                verifier.rejects(i, &zeros)
            });
            let storage = storage.clone();
            let verifier = verifier.clone();
            set.spawn(async move {
                let _permit = permit;
                let checked = storage
                    .read_and_verify(
                        offset,
                        plen,
                        take_scan_buf(plen),
                        skip_holes,
                        move |slice| verifier.verify(i, slice).is_ok(),
                    )
                    .await;
                let Ok((ok, buf)) = checked else {
                    return (i, false);
                };
                let mut pool = SCAN_POOL.lock();
                if pool.running > 0 {
                    pool.bufs.push(buf);
                }
                (i, ok)
            });
        }
        if set.is_empty() && next < total {
            if !batch.is_empty() && found.send(std::mem::take(&mut batch)).await.is_err() {
                return;
            }
            drop(running);
            if hold.wait_for(|held| !*held).await.is_err() {
                return;
            }
            running = RunningScan::start();
            continue;
        }
        let Some(res) = set.join_next().await else {
            break;
        };
        if let Ok((i, ok)) = res {
            read += length_of(i) as u64;
            stats.lock().file_scan = FileScan::Reading(read);
            if ok {
                batch.push(i);
            }
        }
        if !batch.is_empty() && (batch.len() >= MAX_BATCH || last_flush.elapsed() >= BATCH_INTERVAL)
        {
            if found.send(std::mem::take(&mut batch)).await.is_err() {
                return;
            }
            last_flush = Instant::now();
        }
    }
    drop(running);
    if !batch.is_empty() {
        let _ = found.send(batch).await;
    }
    stats.lock().file_scan = FileScan::Pending;
}

pub(super) async fn stamped_files_unchanged(
    storage: &FilesystemStorage,
    info: &crate::core::metainfo::ValidatedTorrentMetaV1Info,
    stamps: Vec<crate::create::FileStamp>,
) -> bool {
    if stamps.is_empty() {
        return false;
    }
    let by_path: HashMap<&[String], &crate::create::FileStamp> =
        stamps.iter().map(|s| (s.path.as_slice(), s)).collect();
    let Some(expected) = storage
        .layout()
        .files()
        .iter()
        .zip(&info.files)
        .enumerate()
        .filter(|(_, (file, _))| !file.padding && file.length > 0)
        .map(|(idx, (file, meta))| {
            storage
                .can_open_existing(idx)
                .then(|| by_path.get(meta.path.as_slice()))
                .flatten()
                .filter(|stamp| stamp.length == file.length)
                .map(|stamp| (file.path.clone(), stamp.length, stamp.modified))
        })
        .collect::<Option<Vec<_>>>()
    else {
        return false;
    };
    let root = storage.layout().root().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut plain_dirs = PlainDirs::default();
        expected.iter().all(|(path, length, modified)| {
            plain_dirs.lead_to(path, &root)
                && std::fs::symlink_metadata(path).is_ok_and(|m| {
                    m.is_file() && m.len() == *length && m.modified().ok() == Some(*modified)
                })
        })
    })
    .await
    .unwrap_or(false)
}

pub(super) fn has_every_piece(piece_tracker: &PieceTracker, lengths: &Lengths) -> bool {
    (0..lengths.total_pieces()).all(|index| {
        lengths
            .validate_piece(index)
            .is_ok_and(|vpi| piece_tracker.has_local(vpi))
    })
}

pub(super) async fn stamp_complete_files(
    storage: &FilesystemStorage,
    info: &crate::core::metainfo::ValidatedTorrentMetaV1Info,
) -> Option<Vec<crate::create::FileStamp>> {
    if storage.flush_has_failed() {
        return None;
    }
    if let Err(e) = storage.sync_written().await {
        tracing::warn!("could not flush a finished torrent before stamping its files: {e}");
        return None;
    }
    if storage
        .layout()
        .files()
        .iter()
        .enumerate()
        .any(|(idx, file)| !file.padding && file.length > 0 && !storage.can_open_existing(idx))
    {
        return None;
    }
    let files: Vec<(PathBuf, u64, Vec<String>)> = storage
        .layout()
        .files()
        .iter()
        .zip(&info.files)
        .filter(|(file, _)| !file.padding && file.length > 0)
        .map(|(file, meta)| (file.path.clone(), file.length, meta.path.clone()))
        .collect();
    tokio::task::spawn_blocking(move || {
        files
            .into_iter()
            .map(|(path, length, components)| {
                let meta = std::fs::metadata(&path)
                    .ok()
                    .filter(|m| m.is_file() && m.len() == length)?;
                Some(crate::create::FileStamp {
                    path: components,
                    length,
                    modified: meta.modified().ok()?,
                })
            })
            .collect::<Option<Vec<_>>>()
    })
    .await
    .ok()
    .flatten()
    .filter(|stamps| !stamps.is_empty())
}

pub(super) async fn known_pieces(
    storage: &FilesystemStorage,
    info: &crate::core::metainfo::ValidatedTorrentMetaV1Info,
    lengths: &Lengths,
    known: KnownFiles,
) -> Vec<u32> {
    let total = lengths.total_pieces();
    match known {
        KnownFiles::Unchecked => Vec::new(),
        KnownFiles::Complete(stamps) => {
            if !stamped_files_unchanged(storage, info, stamps).await {
                return Vec::new();
            }
            storage.stop_watching();
            (0..total).collect()
        }
        KnownFiles::Resumed(record) => {
            let pieces = record.piece_indices(total).unwrap_or_default();
            if storage.disk_state().await != Some(record.disk_state) {
                return Vec::new();
            }
            pieces
        }
    }
}

pub(super) async fn mark_pieces_found(pieces: &[u32], found: &mpsc::Sender<Vec<u32>>) {
    for batch in pieces.chunks(4096) {
        if found.send(batch.to_vec()).await.is_err() {
            return;
        }
    }
}
