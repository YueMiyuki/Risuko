use super::*;

// The piece, the start in it and the length
pub(super) type Block = (u32, u32, u32);

#[derive(Clone, Copy)]
pub(super) struct Order {
    pub(super) block: Block,
    pub(super) offset: u64,
    pub(super) extent: Option<(u64, usize)>,
    pub(super) is_wanted: bool,
}

// A withdrawn order becomes a reject, so one bound holds for both
#[derive(Default)]
struct Owed {
    orders: VecDeque<Order>,
    rejects: VecDeque<Block>,
    has_uploader: bool,
}

// What a peer has asked for and not yet got
pub(super) struct Uploads {
    owed: Mutex<Owed>,
    changed: Notify,
    supports_fast: bool,
}

pub(super) enum Next {
    Order(Order),
    Reject(Block),
}

impl Uploads {
    pub(super) fn new(supports_fast: bool) -> Self {
        Self {
            owed: Mutex::default(),
            changed: Notify::new(),
            supports_fast,
        }
    }

    pub(super) fn len(&self) -> usize {
        let owed = self.owed.lock();
        owed.orders.len() + owed.rejects.len()
    }

    fn contains(&self, block: Block) -> bool {
        self.owed.lock().orders.iter().any(|o| o.block == block)
    }

    // True for the first order of all, somebody has to start serving then
    pub(super) fn add(&self, order: Order) -> bool {
        let mut owed = self.owed.lock();
        owed.orders.push_back(order);
        let is_first = !std::mem::replace(&mut owed.has_uploader, true);
        drop(owed);
        self.changed.notify_one();
        is_first
    }

    pub(super) fn withdraw(&self, is_gone: impl Fn(Block) -> bool) -> bool {
        let mut owed = self.owed.lock();
        let Owed {
            orders, rejects, ..
        } = &mut *owed;
        let before = orders.len();
        orders.retain(|order| {
            let is_gone = is_gone(order.block);
            if is_gone && self.supports_fast {
                rejects.push_back(order.block);
            }
            !is_gone
        });
        let has_changed = orders.len() < before;
        drop(owed);
        if has_changed {
            self.changed.notify_one();
        }
        has_changed
    }

    fn is_next(&self, block: Block) -> bool {
        let owed = self.owed.lock();
        owed.orders.front().is_some_and(|o| o.block == block)
    }

    // False when it was withdrawn meanwhile
    pub(super) fn finish(&self, block: Block) -> bool {
        let mut owed = self.owed.lock();
        owed.orders.pop_front_if(|o| o.block == block).is_some()
    }

    pub(super) async fn next(&self) -> Next {
        loop {
            {
                let mut owed = self.owed.lock();
                if let Some(block) = owed.rejects.pop_front() {
                    return Next::Reject(block);
                }
                if let Some(order) = owed.orders.front() {
                    return Next::Order(*order);
                }
            }
            self.changed.notified().await;
        }
    }
}

fn reject((index, begin, length): Block) -> Message {
    Message::RejectRequest {
        index,
        begin,
        length,
    }
}

fn order_of(
    peer: &mut Peer,
    tracker: &PieceTracker,
    lengths: &Lengths,
    block: Block,
) -> Option<Order> {
    let (index, begin, length) = block;
    let (begin, size) = (u64::from(begin), u64::from(length));
    let vpi = lengths.validate_piece(index).ok()?;
    let piece_len = u64::from(lengths.piece_length_of(vpi));
    let is_metered = peer.am_choking;
    let is_allowed_fast = peer.supports_fast && peer.sent_allowed_fast.contains(&index);
    let served = peer.fast_served.get(&index).copied().unwrap_or(0);
    let can_serve = tracker.has_local(vpi)
        && (1..=MAX_REQUEST_LEN).contains(&length)
        && begin + size <= piece_len
        && (!is_metered || is_allowed_fast && served + size <= piece_len)
        && peer.uploads.len() < MAX_OWED_UPLOADS;
    if !can_serve {
        return None;
    }
    if is_metered {
        *peer.fast_served.entry(index).or_default() += size;
    }
    let piece_offset = lengths.piece_offset(vpi);
    Some(Order {
        block,
        offset: piece_offset + begin,
        extent: crate::read_cache::extent_for(piece_offset, piece_len, begin, size),
        is_wanted: tracker.is_wanted(vpi),
    })
}

// Answers a request that gets nothing with a reject, a repeated one is ignored
pub(super) fn admit_upload(
    peer: &mut Peer,
    tracker: &PieceTracker,
    lengths: &Lengths,
    block: Block,
) -> Option<Order> {
    if peer.uploads.contains(block) {
        return None;
    }
    let order = order_of(peer, tracker, lengths, block);
    if order.is_none() && peer.supports_fast {
        let _ = peer.cmd_tx.try_send(PeerCommand::Send(reject(block)));
    }
    order
}

pub(super) fn cancel_upload(peer: &mut Peer, block: Block) {
    if peer.uploads.withdraw(|other| other == block) {
        if let Some(served) = peer.fast_served.get_mut(&block.0) {
            *served = served.saturating_sub(u64::from(block.2));
        }
    }
}

pub(super) fn drop_choked_uploads(peer: &Peer) {
    let allowed = &peer.sent_allowed_fast;
    peer.uploads
        .withdraw(|(index, ..)| !(peer.supports_fast && allowed.contains(&index)));
}

pub(super) fn piece_frame_cost(length: usize) -> usize {
    (length + PIECE_FRAME_OVERHEAD).max(MIN_PIECE_FRAME_COST)
}

pub(super) fn record_upload_read(
    read: Result<(), &StorageError>,
    is_wanted: bool,
    failures: &AtomicU32,
    stats: &Mutex<TorrentStats>,
) {
    if !is_wanted {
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

// Serves one peer in the order it asked, from its first request to the end of the connection
pub(super) struct Uploader {
    pub(super) uploads: Arc<Uploads>,
    pub(super) storage: Arc<FilesystemStorage>,
    pub(super) lane: mpsc::Sender<Message>,
    pub(super) limiter: Throttle,
    pub(super) stats: Arc<Mutex<TorrentStats>>,
    pub(super) upload_tick: Arc<AtomicU64>,
    pub(super) peer_uploaded: Arc<AtomicU64>,
    pub(super) read_failures: Arc<AtomicU32>,
}

impl Uploader {
    pub(super) async fn run(self) {
        let mut paid = 0;
        // Room comes first, so nothing is read that the writer cannot take yet
        while let Ok(room) = self.lane.reserve().await {
            let answer = tokio::select! {
                biased;
                () = self.lane.closed() => return,
                answer = self.answer(&mut paid) => answer,
            };
            if let Some(message) = answer {
                room.send(message);
            }
        }
    }

    async fn answer(&self, paid: &mut usize) -> Option<Message> {
        let order = match self.uploads.next().await {
            Next::Order(order) => order,
            Next::Reject(block) => return Some(reject(block)),
        };
        let (index, begin, length) = order.block;
        let cost = piece_frame_cost(length as usize);
        while *paid < cost {
            // What a withdrawn block has paid goes to the next one
            if !self.uploads.is_next(order.block) {
                return None;
            }
            let slice = (cost - *paid).min(self.limiter.quantum());
            self.limiter.acquire(slice).await;
            *paid += slice;
        }
        let size = u64::from(length);
        let read = self.read(&order).await;
        let failure = read.as_ref().map(|_| ());
        record_upload_read(failure, order.is_wanted, &self.read_failures, &self.stats);
        if read.is_err() {
            self.storage.distrust(order.offset, size);
        }
        if !self.uploads.finish(order.block) {
            return None;
        }
        let Ok(data) = read else {
            return self.uploads.supports_fast.then(|| reject(order.block));
        };
        *paid -= cost;
        self.upload_tick.fetch_add(size, Ordering::Relaxed);
        self.peer_uploaded.fetch_add(size, Ordering::Relaxed);
        self.stats.lock().uploaded_bytes += size;
        Some(Message::Piece { index, begin, data })
    }

    async fn read(&self, order: &Order) -> Result<Bytes, StorageError> {
        let len = order.block.2 as usize;
        if let Some((start, extent_len)) = order.extent {
            let cached = self
                .storage
                .read_block_cached(start, extent_len, order.offset, len);
            if let Ok(data) = cached.await {
                return Ok(data);
            }
        }
        let read = self.storage.read_owned(order.offset, len).await;
        read.map(Bytes::from)
    }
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
