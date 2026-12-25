use super::*;

pub(super) fn wanted_pieces(
    layout: &FileSet,
    lengths: &Lengths,
    only_files: Option<&[usize]>,
) -> Vec<bool> {
    let total = lengths.total_pieces() as usize;
    let Some(only_files) = only_files else {
        return vec![true; total];
    };
    let mut wanted = vec![false; total];
    let piece_length = lengths.piece_length() as u64;
    for &idx in only_files {
        let Some(file) = layout.files().get(idx) else {
            continue;
        };
        if file.padding || file.length == 0 {
            continue;
        }
        let first = (file.offset / piece_length) as usize;
        let last = ((file.offset + file.length - 1) / piece_length) as usize;
        for flag in wanted.iter_mut().take(last.min(total - 1) + 1).skip(first) {
            *flag = true;
        }
    }
    wanted
}

pub(super) fn selected_file_set(only_files: Option<&[usize]>) -> Option<HashSet<usize>> {
    only_files.map(|files| files.iter().copied().collect())
}

pub(super) async fn apply_storage_selection(
    storage: &FilesystemStorage,
    only_files: Option<Vec<usize>>,
) -> (Option<Vec<usize>>, Result<(), String>, Vec<usize>) {
    let selected = selected_file_set(only_files.as_deref());
    let mut failed = HashSet::new();
    let mut promoted = Vec::new();
    let mut errors = Vec::new();
    for idx in storage.set_selection(selected.as_ref()).await {
        match storage.promote_file(idx).await {
            Ok(()) => promoted.push(idx),
            Err(e) => {
                let path = &storage.layout().files()[idx].path;
                errors.push(format!("{} ({e})", path.display()));
                failed.insert(idx);
            }
        }
    }
    if failed.is_empty() {
        return (only_files, Ok(()), promoted);
    }
    let in_effect = match only_files {
        Some(files) => files
            .into_iter()
            .filter(|idx| !failed.contains(idx))
            .collect(),
        None => (0..storage.layout().files().len())
            .filter(|idx| !failed.contains(idx))
            .collect(),
    };
    (
        Some(in_effect),
        Err(format!(
            "part-file data could not move, left unselected: {}",
            errors.join("; ")
        )),
        promoted,
    )
}

pub(super) fn initial_owned_flags(indices: &[usize], file_count: usize) -> Vec<bool> {
    let mut flags = vec![false; file_count];
    for &idx in indices {
        if let Some(slot) = flags.get_mut(idx) {
            *slot = true;
        }
    }
    flags
}

pub(super) fn owned_file_indices_from(owned_files: &Mutex<Vec<bool>>) -> Vec<usize> {
    owned_files
        .lock()
        .iter()
        .enumerate()
        .filter_map(|(idx, &owned)| owned.then_some(idx))
        .collect()
}

pub(super) async fn resume_record(
    storage: &FilesystemStorage,
    lengths: &Lengths,
    mut pieces: Vec<u8>,
) -> Option<ResumeRecord> {
    let has_any = |pieces: &[u8]| pieces.iter().any(|byte| *byte != 0);
    if !has_any(&pieces) {
        return None;
    }
    let needed = verified_file_lengths(storage.layout(), lengths, &pieces);
    let state = storage.settled_disk_state(needed, Instant::now() + RESUME_RECORD_LIMIT);
    // The deadline alone would not end one lookup that hangs
    let (disk_state, doubtful) = tokio::time::timeout(RESUME_RECORD_LIMIT, state)
        .await
        .ok()??;
    let doubtful = wanted_pieces(storage.layout(), lengths, Some(&doubtful));
    for (index, _) in doubtful.iter().enumerate().filter(|(_, lost)| **lost) {
        pieces[index / 8] &= !(0x80 >> (index % 8));
    }
    has_any(&pieces).then_some(ResumeRecord { pieces, disk_state })
}

fn verified_file_lengths(layout: &FileSet, lengths: &Lengths, pieces: &[u8]) -> Vec<u64> {
    let piece_length = u64::from(lengths.piece_length());
    let verified = |file: &FileInfo| {
        if file.padding || file.length == 0 {
            return 0;
        }
        let end = file.offset + file.length;
        let spanned = (file.offset / piece_length) as u32..=((end - 1) / piece_length) as u32;
        let last = spanned.rev().find(|&index| bitfield_has(pieces, index));
        last.map_or(0, |index| {
            end.min((u64::from(index) + 1) * piece_length) - file.offset
        })
    };
    layout.files().iter().map(verified).collect()
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn restart_verification(
    verifier: &PieceVerifier,
    storage: &Arc<FilesystemStorage>,
    lengths: Lengths,
    only_files: Option<&[usize]>,
    stats: &Arc<Mutex<TorrentStats>>,
    piece_tracker: &mut PieceTracker,
    chunk_tracker: &mut ChunkTracker,
    piece_assemblies: &mut HashMap<u32, PieceAssembly>,
    scan_task: &mut Option<tokio::task::JoinHandle<Prepared>>,
    scan_rx: &mut Option<mpsc::Receiver<Vec<u32>>>,
    hold: watch::Receiver<bool>,
    selection: &Arc<Mutex<Option<HashSet<usize>>>>,
) {
    if let Some(task) = scan_task.take() {
        task.abort();
        let _ = task.await;
        storage.stop_preparing().await;
    }
    *piece_tracker = PieceTracker::new(lengths).with_order_salt(rand::rng().random::<u64>());
    piece_tracker.set_wanted(wanted_pieces(storage.layout(), &lengths, only_files));
    *chunk_tracker = ChunkTracker::new(lengths).with_padding(storage.layout().padding_ranges());
    piece_assemblies.clear();
    {
        let mut s = stats.lock();
        s.file_progress = Arc::new(vec![0; storage.layout().files().len()]);
        s.progress_bytes = 0;
        s.left_bytes = piece_tracker.bytes_left();
        s.file_scan = FileScan::Pending;
        s.finished = false;
    }
    storage.watch_files();
    let (tx, rx) = mpsc::channel::<Vec<u32>>(16);
    *scan_rx = Some(rx);
    let verifier = verifier.clone();
    let storage = Arc::clone(storage);
    let selection = Arc::clone(selection);
    let stats = Arc::clone(stats);
    *scan_task = Some(tokio::spawn(async move {
        let open = tx.clone();
        let scan_hold = hold.clone();
        scan_existing_pieces(
            &SCAN_BUDGET,
            &verifier,
            &storage,
            &lengths,
            &[],
            scan_hold,
            &stats,
            tx,
        )
        .await;
        let prepared = prepare_files(&storage, &selection, false, hold).await;
        drop(open);
        prepared
    }));
}

type Prepared = (Option<HashSet<usize>>, Result<(), StorageError>);

pub(super) async fn prepare_files(
    storage: &FilesystemStorage,
    selection: &Mutex<Option<HashSet<usize>>>,
    only_empty: bool,
    mut hold: watch::Receiver<bool>,
) -> Prepared {
    loop {
        let selected = selection.lock().clone();
        let watched = hold.clone();
        let paused = move || *watched.borrow();
        let result = storage
            .preallocate_selected(selected.as_ref(), only_empty, paused)
            .await;
        match result {
            Ok(false) if hold.wait_for(|held| !*held).await.is_ok() => {}
            result => return (selected, result.map(drop)),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn select_files(
    storage: &FilesystemStorage,
    files: Option<Vec<usize>>,
    lengths: &Lengths,
    piece_tracker: &mut PieceTracker,
    chunk_tracker: &mut ChunkTracker,
    piece_assemblies: &mut HashMap<u32, PieceAssembly>,
    stats: &Mutex<TorrentStats>,
    scanning: bool,
    halted: bool,
) -> (Option<Vec<usize>>, Result<(), String>, Option<String>) {
    let (only_files, applied, promoted) = apply_storage_selection(storage, files).await;
    piece_tracker.set_wanted(wanted_pieces(
        storage.layout(),
        lengths,
        only_files.as_deref(),
    ));
    drop_unwanted_partial_pieces(piece_tracker, chunk_tracker, piece_assemblies, lengths);
    stats.lock().left_bytes = piece_tracker.bytes_left();
    sync_owned_files(storage, stats);
    if scanning {
        return (only_files, applied, None);
    }
    let file_progress = Arc::clone(&stats.lock().file_progress);
    storage
        .settle_promoted_files(&promoted, &file_progress)
        .await;
    let error = finish_if_complete(storage, stats, piece_tracker.is_complete(), halted).await;
    (only_files, applied, error)
}
