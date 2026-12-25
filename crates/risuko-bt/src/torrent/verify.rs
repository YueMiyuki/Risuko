use super::*;

pub(super) fn rest_piece(rests: &mut HashMap<u32, Instant>, index: u32, rest: Duration) {
    let now = Instant::now();
    if rests.len() >= MAX_CHOKE_REJECTED {
        rests.retain(|_, until| *until > now);
    }
    if rests.len() < MAX_CHOKE_REJECTED {
        rests.insert(index, now + rest);
    }
}

pub(super) fn release_webseed_inflight(
    inflight: &mut HashSet<u32>,
    piece_tracker: &mut PieceTracker,
    lengths: &Lengths,
) {
    for idx in inflight.drain() {
        if let Ok(vpi) = lengths.validate_piece(idx) {
            piece_tracker.clear_in_flight(vpi);
        }
    }
}

pub(super) type ChunkDigest = (Option<IpAddr>, [u8; 20]);

pub(super) const MAX_FAILED_COPIES: usize = 128;

#[derive(Default)]
pub(super) struct FailedCopies {
    pub(super) map: HashMap<u32, Arc<Vec<ChunkDigest>>>,
    order: VecDeque<u32>,
}

impl FailedCopies {
    pub(super) fn get(&self, piece: u32) -> Option<Arc<Vec<ChunkDigest>>> {
        self.map.get(&piece).cloned()
    }

    pub(super) fn insert(&mut self, piece: u32, copy: Arc<Vec<ChunkDigest>>) {
        if self.map.insert(piece, copy).is_none() {
            self.order.push_back(piece);
        }
        while self.map.len() > MAX_FAILED_COPIES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.map.remove(&oldest);
        }
    }

    fn remove(&mut self, piece: u32) {
        if self.map.remove(&piece).is_some() {
            self.order.retain(|p| *p != piece);
        }
    }
}

pub(super) type SharedFailedCopies = Arc<Mutex<FailedCopies>>;

pub(super) fn chunk_digests(buf: &[u8], sources: &[Option<ChunkSource>]) -> Vec<ChunkDigest> {
    buf.chunks(crate::core::CHUNK_SIZE as usize)
        .zip(sources.iter().copied())
        .map(|(chunk, source)| {
            (
                source.and_then(ChunkSource::peer),
                *crate::core::hash::sha1(chunk).as_bytes(),
            )
        })
        .collect()
}

pub(super) fn differing_sources(failed: &[ChunkDigest], good: &[ChunkDigest]) -> Vec<IpAddr> {
    let mut out: Vec<IpAddr> = failed
        .iter()
        .zip(good)
        .filter(|(f, g)| f.1 != g.1)
        .filter_map(|(f, _)| f.0)
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

const QUICK_REFETCHES: usize = 3;
const MAX_FAILED_REST: Duration = Duration::from_secs(600);

pub(super) struct CorruptionTracker {
    ban_after: Option<u8>,
    pub(super) strikes: HashMap<IpAddr, u8>,
    pub(super) copies: SharedFailedCopies,
    failures: HashMap<u32, usize>,
}

impl CorruptionTracker {
    pub(super) fn new(ban_after: Option<u8>) -> Self {
        Self {
            ban_after: ban_after.map(|n| n.max(1)),
            strikes: HashMap::new(),
            copies: Arc::new(Mutex::new(FailedCopies::default())),
            failures: HashMap::new(),
        }
    }

    // Without a rest, a piece that no peer has right is fetched for ever at full speed
    pub(super) fn peers_to_rest(&mut self, vr: &VerifyResult) -> Vec<IpAddr> {
        let failures = self.failures.entry(vr.piece_index).or_insert(0);
        *failures += 1;
        let peers = &vr.contributors;
        if *failures < QUICK_REFETCHES {
            return Vec::new();
        }
        let half = peers.len().div_ceil(2);
        (0..half)
            .map(|i| peers[(*failures * half + i) % peers.len()])
            .collect()
    }

    // A fixed rest can end before slow peers finish the piece, so a bad one spoils it for ever
    pub(super) fn rest_for(&self, piece: u32) -> Duration {
        let failures = self.failures.get(&piece).copied().unwrap_or(0);
        let doublings = failures.saturating_sub(QUICK_REFETCHES).min(5) as u32;
        (REJECT_RETRY_BACKOFF * 2u32.pow(doublings)).min(MAX_FAILED_REST)
    }

    pub(super) fn copies_handle(&self) -> Option<SharedFailedCopies> {
        self.ban_after.map(|_| self.copies.clone())
    }

    pub(super) fn record_result(&mut self, vr: &VerifyResult) -> Vec<IpAddr> {
        if vr.verify_ok {
            self.failures.remove(&vr.piece_index);
        }
        if self.ban_after.is_none() || vr.hash_conflict {
            return Vec::new();
        }
        if vr.verify_ok {
            self.copies.lock().remove(vr.piece_index);
            return self.record_strikes(&vr.culprits);
        }
        if vr.from_webseed {
            return Vec::new();
        }
        match vr.contributors.as_slice() {
            [only] => self.record_strikes(std::slice::from_ref(only)),
            _ => {
                if let Some(copy) = &vr.failed_copy {
                    self.copies.lock().insert(vr.piece_index, copy.clone());
                }
                Vec::new()
            }
        }
    }

    pub(super) fn record_strikes(&mut self, ips: &[IpAddr]) -> Vec<IpAddr> {
        let Some(ban_after) = self.ban_after else {
            return Vec::new();
        };
        let mut ban = Vec::new();
        for ip in ips {
            let strikes = self.strikes.entry(*ip).or_insert(0);
            *strikes = strikes.saturating_add(1);
            if *strikes >= ban_after {
                ban.push(*ip);
            }
        }
        for ip in &ban {
            self.strikes.remove(ip);
        }
        if self.strikes.len() > MAX_PEX_SOURCE_ENTRIES {
            self.strikes.clear();
        }
        ban
    }
}

pub(super) struct DiskQueue {
    tasks: tokio::task::JoinSet<VerifyResult>,
    pub(super) sizes: HashMap<tokio::task::Id, u64>,
    pub(super) queued_bytes: u64,
    limit: u64,
    write_failures: u32,
    pub(super) halted: Option<String>,
}

pub(super) fn disk_queue_limit(piece_length: u32) -> u64 {
    MAX_QUEUED_DISK_BYTES.max(u64::from(piece_length).saturating_mul(3))
}

pub(super) const MAX_WRITE_FAILURES: u32 = 3;
pub(super) const MAX_READ_FAILURES: u32 = 3;

#[derive(Debug, PartialEq)]
pub(super) struct WriteHalt {
    pub(super) error: String,
    pub(super) storage: bool,
}

impl DiskQueue {
    pub(super) fn new(limit: u64) -> Self {
        Self {
            tasks: tokio::task::JoinSet::new(),
            sizes: HashMap::new(),
            queued_bytes: 0,
            limit: limit.max(1),
            write_failures: 0,
            halted: None,
        }
    }

    pub(super) fn record_write(&mut self, result: &VerifyResult) -> Option<WriteHalt> {
        let halt = match &result.write_error {
            Some(error) => {
                self.write_failures = self.write_failures.saturating_add(1);
                (self.write_failures >= MAX_WRITE_FAILURES).then(|| WriteHalt {
                    error: format!("Disk write failed: {error}"),
                    storage: true,
                })
            }
            None if result.hash_conflict => Some(WriteHalt {
                error: format!(
                    "Piece {} matches its v1 hash but not its v2 hash; the torrent's hashes disagree",
                    result.piece_index
                ),
                storage: false,
            }),
            None if result.verify_ok => {
                self.write_failures = 0;
                None
            }
            None => None,
        };
        match halt {
            Some(halt) if self.halted.is_none() => {
                self.halted = Some(halt.error.clone());
                Some(halt)
            }
            _ => None,
        }
    }

    pub(super) fn halt(&mut self, error: String) {
        if self.halted.is_none() {
            self.halted = Some(error);
        }
    }

    pub(super) fn resume(&mut self) {
        self.write_failures = 0;
        self.halted = None;
    }

    pub(super) fn spawn<F>(&mut self, bytes: u64, task: F)
    where
        F: std::future::Future<Output = VerifyResult> + Send + 'static,
    {
        let id = self.tasks.spawn(task).id();
        self.sizes.insert(id, bytes);
        self.queued_bytes += bytes;
    }

    pub(super) fn is_full(&self) -> bool {
        self.halted.is_some() || self.queued_bytes >= self.limit
    }

    pub(super) fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    fn settle(
        &mut self,
        joined: Result<(tokio::task::Id, VerifyResult), tokio::task::JoinError>,
    ) -> Result<VerifyResult, tokio::task::JoinError> {
        let id = match &joined {
            Ok((id, _)) => *id,
            Err(e) => e.id(),
        };
        if let Some(bytes) = self.sizes.remove(&id) {
            self.queued_bytes -= bytes;
        }
        joined.map(|(_, result)| result)
    }

    pub(super) async fn join_next(
        &mut self,
    ) -> Option<Result<VerifyResult, tokio::task::JoinError>> {
        let joined = self.tasks.join_next_with_id().await?;
        Some(self.settle(joined))
    }

    pub(super) fn try_join_next(&mut self) -> Option<Result<VerifyResult, tokio::task::JoinError>> {
        let joined = self.tasks.try_join_next_with_id()?;
        Some(self.settle(joined))
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn process_verify_result(
    vr: VerifyResult,
    lengths: &Lengths,
    piece_tracker: &mut PieceTracker,
    chunk_tracker: &mut ChunkTracker,
    peers: &mut HashMap<u32, Peer>,
    storage: &Arc<FilesystemStorage>,
    stats: &Arc<Mutex<TorrentStats>>,
    piece_assemblies: &mut HashMap<u32, PieceAssembly>,
    corruption: &mut CorruptionTracker,
    blocklist: &RwLock<BlockList>,
    halted: bool,
) -> Option<String> {
    let Ok(vpi) = lengths.validate_piece(vr.piece_index) else {
        return None;
    };
    if vr.write_error.is_some() || !vr.verify_ok {
        piece_tracker.clear_in_flight(vpi);
    }
    let ban = corruption.record_result(&vr);
    if !ban.is_empty() {
        ban_peers(&ban, blocklist, peers);
        tracing::warn!(
            "piece {} hash check: banned {} peer(s) that sent corrupt data",
            vr.piece_index,
            ban.len()
        );
    }
    if vr.from_webseed && (vr.write_error.is_some() || !vr.verify_ok) {
        return None;
    }
    piece_assemblies.remove(&vr.piece_index);
    if vr.write_error.is_some() {
        tracing::warn!(
            "piece {} disk write failed; will re-request",
            vr.piece_index
        );
        cancel_piece_outstanding(peers, vr.piece_index);
        chunk_tracker.reset_piece(vpi);
        reinterest_holders(peers, vr.piece_index);
        return None;
    }
    if vr.verify_ok {
        let became_local = mark_verified_piece_local(piece_tracker, vpi);
        chunk_tracker.forget_piece(vpi);
        cancel_piece_outstanding(peers, vr.piece_index);
        broadcast_have(peers, vr.piece_index);
        for peer in peers.values_mut() {
            peer.remote_allowed_fast.remove(&vr.piece_index);
            peer.suggested_pieces.remove(&vr.piece_index);
        }
        if became_local {
            let complete = piece_tracker.is_complete();
            for peer in peers.values_mut() {
                if complete || (peer.am_interested && bitfield_has(&peer.bitfield, vr.piece_index))
                {
                    refresh_interest(peer, piece_tracker);
                }
            }
        }
        let completed_files = {
            let mut s = stats.lock();
            let completed = if became_local {
                add_piece_progress(&mut s, lengths, storage.layout(), vpi)
            } else {
                Vec::new()
            };
            s.left_bytes = piece_tracker.bytes_left();
            s.owned_files = storage.owned_file_indices();
            completed
        };
        storage.files_completed(&completed_files).await;
        finish_if_complete(storage, stats, piece_tracker.is_complete(), halted).await
    } else {
        tracing::debug!("piece {} verify failed", vr.piece_index);
        cancel_piece_outstanding(peers, vr.piece_index);
        chunk_tracker.reset_piece(vpi);
        reinterest_holders(peers, vr.piece_index);
        let resting = corruption.peers_to_rest(&vr);
        let rest = corruption.rest_for(vr.piece_index);
        for peer in peers.values_mut() {
            if resting.contains(&peer.addr.ip()) {
                peer.rest_failed_piece(vr.piece_index, rest);
            }
        }
        None
    }
}

pub(super) async fn finish_if_complete(
    storage: &FilesystemStorage,
    stats: &Mutex<TorrentStats>,
    complete: bool,
    halted: bool,
) -> Option<String> {
    let error = if halted {
        None
    } else if complete {
        let flushed = storage.sync_written().await;
        note_failed_flush(storage, stats);
        (flushed.err()).map(|e| format!("Could not flush downloaded data to disk: {e}"))
    } else {
        (storage.keeps_files()).then(|| KEPT_FILES_CHANGED.to_string())
    };
    let mut s = stats.lock();
    if let Some(error) = &error {
        s.set_error(error.clone(), true);
    }
    let finished = complete && !halted && error.is_none();
    if finished && !s.finished {
        if let Some(signal) = &s.finished_signal {
            signal.notify_one();
        }
    }
    s.finished = finished;
    error
}

pub(super) fn note_failed_flush(storage: &FilesystemStorage, stats: &Mutex<TorrentStats>) {
    if !stats.lock().flush_failed && storage.flush_has_failed() {
        stats.lock().flush_failed = true;
    }
}

pub(super) fn sync_owned_files(storage: &FilesystemStorage, stats: &Mutex<TorrentStats>) {
    let owned = storage.owned_file_indices();
    let mut s = stats.lock();
    if s.owned_files != owned {
        s.owned_files = owned;
    }
}

pub(super) fn mark_verified_piece_local(
    pt: &mut PieceTracker,
    vpi: crate::core::ValidPieceIndex,
) -> bool {
    let was_local = pt.has_local(vpi);
    pt.set_local(vpi, true);
    !was_local
}

pub(super) fn add_piece_progress(
    stats: &mut TorrentStats,
    lengths: &Lengths,
    layout: &FileSet,
    vpi: crate::core::ValidPieceIndex,
) -> Vec<usize> {
    let offset = lengths.piece_offset(vpi);
    let len = lengths.piece_length_of(vpi) as u64;
    stats.progress_bytes = stats.progress_bytes.saturating_add(len);
    let file_progress = Arc::make_mut(&mut stats.file_progress);
    if file_progress.len() < layout.files().len() {
        file_progress.resize(layout.files().len(), 0);
    }
    let mut completed = Vec::new();
    for span in layout.spans_for(offset, len) {
        let length = layout.files()[span.file_index].length;
        let done = &mut file_progress[span.file_index];
        let before = *done;
        *done = before.saturating_add(span.len);
        if before < length && *done >= length {
            completed.push(span.file_index);
        }
    }
    completed
}

pub(super) fn peer_bitfield_progress(bitfield: &[u8], total_pieces: usize) -> f64 {
    if total_pieces == 0 {
        return 0.0;
    }
    let full_bytes = total_pieces / 8;
    let mut ones: u64 = bitfield[..full_bytes.min(bitfield.len())]
        .iter()
        .map(|b| u64::from(b.count_ones()))
        .sum();
    let trailing_bits = total_pieces % 8;
    if trailing_bits > 0 {
        if let Some(&b) = bitfield.get(full_bytes) {
            let mask = 0xffu8 << (8 - trailing_bits);
            ones += u64::from((b & mask).count_ones());
        }
    }
    ones as f64 / total_pieces as f64
}
