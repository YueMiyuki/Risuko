use super::*;

#[derive(Default)]
pub(super) struct PendingUploads {
    pub(super) keys: HashSet<(u32, u32, u32)>,
    pub(super) live: usize,
    pub(super) live_bytes: u64,
    pub(super) owed: VecDeque<(u32, u32, u32)>,
    turn: Arc<tokio::sync::Mutex<()>>,
    pub(super) paid: usize,
}

impl PendingUploads {
    fn admit(&mut self, key: (u32, u32, u32)) -> bool {
        let full = self.live >= MAX_PENDING_UPLOAD_REQUESTS
            || self.live_bytes + u64::from(key.2) > MAX_PENDING_UPLOAD_BYTES;
        !self.keys.contains(&key) && !full && self.insert(key)
    }

    pub(super) fn insert(&mut self, key: (u32, u32, u32)) -> bool {
        let added = self.keys.insert(key);
        if added {
            self.live += 1;
            self.live_bytes += u64::from(key.2);
        }
        added
    }

    fn reserve_deferred(&mut self) -> bool {
        if self.live >= MAX_PENDING_UPLOAD_REQUESTS {
            return false;
        }
        self.live += 1;
        true
    }

    pub(super) fn remove(&mut self, key: &(u32, u32, u32)) -> bool {
        self.keys.remove(key)
    }

    fn contains(&self, key: &(u32, u32, u32)) -> bool {
        self.keys.contains(key)
    }

    fn retain(&mut self, keep: impl FnMut(&(u32, u32, u32)) -> bool) {
        self.keys.retain(keep);
    }
}

pub(super) struct LiveUpload {
    pub(super) pending: Arc<Mutex<PendingUploads>>,
    pub(super) bytes: u64,
}

impl Drop for LiveUpload {
    fn drop(&mut self) {
        let mut pending = self.pending.lock();
        pending.live = pending.live.saturating_sub(1);
        pending.live_bytes = pending.live_bytes.saturating_sub(self.bytes);
    }
}

pub(super) fn admit_upload_request(
    peer: &mut Peer,
    piece_tracker: &PieceTracker,
    lengths: &Lengths,
    key: (u32, u32, u32),
) -> Option<(u64, u64, LiveUpload)> {
    let (index, begin, length) = key;
    if peer.pending_uploads.lock().contains(&key) {
        return None;
    }
    let metered = peer.am_choking;
    let checked = (|| {
        let vpi = lengths.validate_piece(index).ok()?;
        let fast_allowed = peer.supports_fast && peer.sent_allowed_fast.contains(&index);
        if !piece_tracker.has_local(vpi) || (metered && !fast_allowed) {
            return None;
        }
        let piece_len = lengths.piece_length_of(vpi) as u64;
        let served = peer.fast_served.get(&index).copied().unwrap_or(0);
        let fits = length != 0
            && length <= MAX_REQUEST_LEN
            && (begin as u64).saturating_add(length as u64) <= piece_len
            && !(metered && served + u64::from(length) > piece_len);
        (fits && peer.pending_uploads.lock().admit(key)).then_some((vpi, piece_len))
    })();
    let Some((vpi, piece_len)) = checked else {
        send_fast_reject(peer, index, begin, length);
        return None;
    };
    let live = LiveUpload {
        pending: Arc::clone(&peer.pending_uploads),
        bytes: u64::from(length),
    };
    if metered {
        *peer.fast_served.entry(index).or_default() += u64::from(length);
    }
    Some((lengths.piece_offset(vpi), piece_len, live))
}

pub(super) fn cancel_upload_request(peer: &mut Peer, key: (u32, u32, u32)) -> bool {
    let (index, begin, length) = key;
    let dropped = peer.pending_uploads.lock().remove(&key);
    if dropped {
        if let Some(served) = peer.fast_served.get_mut(&index) {
            *served = served.saturating_sub(u64::from(length));
        }
        if peer.supports_fast
            && !send_cancel_reject(&peer.pending_uploads, &peer.cmd_tx, index, begin, length)
        {
            abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
        }
    }
    dropped
}

fn send_cancel_reject(
    pending: &Arc<Mutex<PendingUploads>>,
    cmd_tx: &mpsc::Sender<PeerCommand>,
    index: u32,
    begin: u32,
    length: u32,
) -> bool {
    let cmd = PeerCommand::Send(Message::RejectRequest {
        index,
        begin,
        length,
    });
    let queued = send_reliably_holding(cmd_tx, cmd, || {
        pending.lock().reserve_deferred().then(|| LiveUpload {
            pending: Arc::clone(pending),
            bytes: 0,
        })
    });
    if queued {
        return true;
    }
    let mut pending = pending.lock();
    if pending.owed.len() >= MAX_PENDING_UPLOAD_REQUESTS {
        return false;
    }
    pending.owed.push_back((index, begin, length));
    true
}

pub(super) fn flush_owed_rejects(peer: &Peer) {
    let mut pending = peer.pending_uploads.lock();
    while let Some(&(index, begin, length)) = pending.owed.front() {
        let reject = Message::RejectRequest {
            index,
            begin,
            length,
        };
        if peer.cmd_tx.try_send(PeerCommand::Send(reject)).is_err() {
            break;
        }
        pending.owed.pop_front();
    }
}

fn send_fast_reject(peer: &Peer, index: u32, begin: u32, length: u32) {
    if peer.supports_fast {
        let _ = peer
            .cmd_tx
            .try_send(PeerCommand::Send(Message::RejectRequest {
                index,
                begin,
                length,
            }));
    }
}

pub(super) struct UploadJob {
    pub(super) pending: Arc<Mutex<PendingUploads>>,
    pub(super) storage: Arc<FilesystemStorage>,
    pub(super) lane: UploadLane,
    pub(super) stats: Arc<Mutex<TorrentStats>>,
    pub(super) upload_tick: Arc<AtomicU64>,
    pub(super) read_failures: Arc<AtomicU32>,
    pub(super) peer_uploaded: Arc<AtomicU64>,
    pub(super) peer_uploaded_total: Arc<AtomicU64>,
    pub(super) limiter: Throttle,
    pub(super) supports_fast: bool,
    pub(super) key: (u32, u32, u32),
    pub(super) offset: u64,
    pub(super) extent: Option<(u64, usize)>,
    pub(super) wanted: bool,
    pub(super) live: LiveUpload,
}

pub(super) fn piece_frame_cost(length: usize) -> usize {
    (length + PIECE_FRAME_OVERHEAD).max(MIN_PIECE_FRAME_COST)
}

pub(super) fn record_upload_read(
    read: Result<(), &StorageError>,
    wanted: bool,
    failures: &AtomicU32,
    stats: &Mutex<TorrentStats>,
) {
    if !wanted {
        return;
    }
    let Err(error) = read else {
        failures.store(0, Ordering::Relaxed);
        return;
    };
    if failures.fetch_add(1, Ordering::Relaxed).saturating_add(1) >= MAX_READ_FAILURES {
        let mut s = stats.lock();
        if s.error.is_none() {
            s.set_error(format!("Disk read failed: {error}"), true);
        }
    }
}

pub(super) fn halt_pause_is_due(paused: bool, write_halted: bool, read_failures: u32) -> bool {
    !paused && (write_halted || read_failures >= MAX_READ_FAILURES)
}

pub(super) async fn serve_upload(job: UploadJob) {
    let UploadJob {
        pending,
        storage,
        lane,
        stats,
        upload_tick,
        read_failures,
        peer_uploaded,
        peer_uploaded_total,
        limiter,
        supports_fast,
        key: request_key,
        offset,
        extent,
        wanted,
        live: _live,
    } = job;
    let (index, begin, length) = request_key;
    let upload_len = length as u64;
    let Ok(permit) = lane.reserve().await else {
        pending.lock().remove(&request_key);
        return;
    };
    let turn = Arc::clone(&pending.lock().turn);
    {
        // One block per peer books the limiter at a time, so canceled ones use no upload budget
        let _turn = turn.lock().await;
        if !lane.is_closed() && pending.lock().contains(&request_key) {
            let cost = piece_frame_cost(length as usize);
            let mut paid = {
                let mut pending = pending.lock();
                let prepaid = pending.paid.min(cost);
                pending.paid -= prepaid;
                prepaid
            };
            while paid < cost {
                if !pending.lock().contains(&request_key) {
                    break;
                }
                let slice = (cost - paid).min(limiter.quantum());
                tokio::select! {
                    biased;
                    () = lane.closed() => break,
                    () = limiter.acquire(slice) => {
                        paid += slice;
                    }
                }
            }
            // What was paid for a block canceled during the wait goes to the next one
            if !lane.is_closed() {
                let mut pending = pending.lock();
                if !pending.contains(&request_key) {
                    pending.paid += paid;
                }
            }
        }
    }
    if lane.is_closed() {
        pending.lock().remove(&request_key);
        return;
    }
    if !pending.lock().contains(&request_key) {
        return;
    }
    let cached = match extent {
        Some((ext_start, ext_len)) => storage
            .read_block_cached(ext_start, ext_len, offset, length as usize)
            .await
            .ok(),
        None => None,
    };
    let read = match cached {
        Some(data) => Ok(data),
        None => storage
            .read_owned(offset, length as usize)
            .await
            .map(Bytes::from),
    };
    record_upload_read(read.as_ref().map(|_| ()), wanted, &read_failures, &stats);
    let Ok(data) = read else {
        storage.distrust(offset, upload_len);
        if pending.lock().remove(&request_key) && supports_fast {
            permit.send(Message::RejectRequest {
                index,
                begin,
                length,
            });
        }
        return;
    };
    if !pending.lock().remove(&request_key) {
        return;
    }
    permit.send(Message::Piece { index, begin, data });
    upload_tick.fetch_add(upload_len, Ordering::Relaxed);
    peer_uploaded.fetch_add(upload_len, Ordering::Relaxed);
    peer_uploaded_total.fetch_add(upload_len, Ordering::Relaxed);
    stats.lock().uploaded_bytes += upload_len;
}

pub(super) enum UploadLane {
    Piece(mpsc::Sender<Message>),
    Control(mpsc::Sender<PeerCommand>),
}

enum UploadSlot {
    Piece(mpsc::OwnedPermit<Message>),
    Control(mpsc::OwnedPermit<PeerCommand>),
}

impl UploadLane {
    pub(super) fn new(
        cmd_tx: &mpsc::Sender<PeerCommand>,
        piece_tx: Option<&mpsc::Sender<Message>>,
    ) -> Self {
        match piece_tx {
            Some(tx) => Self::Piece(tx.clone()),
            None => Self::Control(cmd_tx.clone()),
        }
    }

    fn is_closed(&self) -> bool {
        match self {
            Self::Piece(tx) => tx.is_closed(),
            Self::Control(tx) => tx.is_closed(),
        }
    }

    async fn closed(&self) {
        match self {
            Self::Piece(tx) => tx.closed().await,
            Self::Control(tx) => tx.closed().await,
        }
    }

    async fn reserve(&self) -> Result<UploadSlot, ()> {
        match self {
            Self::Piece(tx) => tx
                .clone()
                .reserve_owned()
                .await
                .map(UploadSlot::Piece)
                .map_err(|_| ()),
            Self::Control(tx) => tx
                .clone()
                .reserve_owned()
                .await
                .map(UploadSlot::Control)
                .map_err(|_| ()),
        }
    }
}

impl UploadSlot {
    fn send(self, msg: Message) {
        match self {
            Self::Piece(permit) => {
                permit.send(msg);
            }
            Self::Control(permit) => {
                permit.send(PeerCommand::Send(msg));
            }
        }
    }
}

fn send_reliably(cmd_tx: &mpsc::Sender<PeerCommand>, cmd: PeerCommand) {
    send_reliably_holding(cmd_tx, cmd, || Some(()));
}

fn send_reliably_holding<G: Send + 'static>(
    cmd_tx: &mpsc::Sender<PeerCommand>,
    cmd: PeerCommand,
    guard: impl FnOnce() -> Option<G>,
) -> bool {
    let cmd = match cmd_tx.try_send(cmd) {
        Err(mpsc::error::TrySendError::Full(cmd)) => cmd,
        _ => return true,
    };
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return false;
    };
    let Some(guard) = guard() else {
        return false;
    };
    let cmd_tx = cmd_tx.clone();
    handle.spawn(async move {
        let _guard = guard;
        let _ = cmd_tx.send(cmd).await;
    });
    true
}

pub(super) fn send_owed_reject(
    cmd_tx: &mpsc::Sender<PeerCommand>,
    index: u32,
    begin: u32,
    length: u32,
) {
    send_reliably(
        cmd_tx,
        PeerCommand::Send(Message::RejectRequest {
            index,
            begin,
            length,
        }),
    );
}

pub(super) fn drop_choked_uploads(peer: &Peer) {
    peer.pending_uploads
        .lock()
        .retain(|&(index, begin, length)| {
            if !peer.supports_fast {
                return false;
            }
            if peer.sent_allowed_fast.contains(&index) {
                return true;
            }
            send_owed_reject(&peer.cmd_tx, index, begin, length);
            false
        });
}

pub(super) const MAX_QUEUED_BULK_REPLIES: usize = 16;

pub(super) fn reply_queue_backed_up(cmd_tx: &mpsc::Sender<PeerCommand>) -> bool {
    cmd_tx.max_capacity() - cmd_tx.capacity() > MAX_QUEUED_BULK_REPLIES
}

pub(super) fn send_bulk_reply(
    slots: &Arc<Semaphore>,
    limiter: &Throttle,
    cmd_tx: &mpsc::Sender<PeerCommand>,
    reply: Message,
    cost: usize,
    reject: Message,
) {
    let Ok(permit) = Arc::clone(slots).try_acquire_owned() else {
        let _ = cmd_tx.try_send(PeerCommand::Send(reject));
        return;
    };
    let limiter = limiter.clone();
    let cmd_tx = cmd_tx.clone();
    tokio::spawn(async move {
        limiter.acquire(cost).await;
        let _ = cmd_tx.send(PeerCommand::Send(reply)).await;
        drop(permit);
    });
}

pub(super) fn serve_ut_metadata(
    peer: &Peer,
    payload: &Bytes,
    info_bytes: &[u8],
    limiter: &Throttle,
) {
    let Some(msg) = crate::wire::extended::parse_ut_metadata(payload.clone()) else {
        return;
    };
    if msg.msg_type != ut_metadata_type::REQUEST {
        return;
    }
    let total = info_bytes.len();
    let total_pieces = total.div_ceil(META_PIECE_SIZE);
    let piece = msg.piece;
    if piece < 0 || (piece as usize) >= total_pieces || reply_queue_backed_up(&peer.cmd_tx) {
        if let Some(their_id) = peer.their_ut_metadata_id {
            let reject = crate::wire::extended::ut_metadata_reject(piece);
            let _ = peer.cmd_tx.try_send(PeerCommand::Send(Message::Extended {
                ext_id: their_id,
                payload: reject,
            }));
        }
        return;
    }
    let Some(their_id) = peer.their_ut_metadata_id else {
        return;
    };
    let start = piece as usize * META_PIECE_SIZE;
    let end = (start + META_PIECE_SIZE).min(total);
    let block = &info_bytes[start..end];
    let data = ut_metadata_data(piece, total as i64, block);
    let cost = data.len();
    send_bulk_reply(
        &peer.leaf_slots,
        limiter,
        &peer.cmd_tx,
        Message::Extended {
            ext_id: their_id,
            payload: data,
        },
        cost,
        Message::Extended {
            ext_id: their_id,
            payload: crate::wire::extended::ut_metadata_reject(piece),
        },
    );
}
