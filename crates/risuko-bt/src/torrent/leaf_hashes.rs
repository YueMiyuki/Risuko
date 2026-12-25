use super::*;

pub(super) type LeafBlocks = Arc<[crate::core::Id32]>;

#[derive(Default)]
pub(super) struct LeafHashCache {
    pub(super) entries: HashMap<(usize, u32), (LeafBlocks, u64)>,
    order: VecDeque<((usize, u32), u64)>,
    pub(super) bytes: usize,
    clock: u64,
}

impl LeafHashCache {
    pub(super) fn get(&mut self, key: (usize, u32)) -> Option<LeafBlocks> {
        let (blocks, used) = self.entries.get_mut(&key)?;
        self.clock += 1;
        *used = self.clock;
        let blocks = Arc::clone(blocks);
        self.order.push_back((key, self.clock));
        self.compact();
        Some(blocks)
    }

    pub(super) fn insert(&mut self, key: (usize, u32), blocks: LeafBlocks) {
        let size = blocks.len() * 32;
        if size > LEAF_HASH_CACHE_BYTES {
            return;
        }
        if let Some((old, _)) = self.entries.remove(&key) {
            self.bytes -= old.len() * 32;
        }
        while self.bytes + size > LEAF_HASH_CACHE_BYTES {
            let Some((oldest, stamp)) = self.order.pop_front() else {
                break;
            };
            if self
                .entries
                .get(&oldest)
                .is_some_and(|(_, used)| *used == stamp)
            {
                if let Some((evicted, _)) = self.entries.remove(&oldest) {
                    self.bytes -= evicted.len() * 32;
                }
            }
        }
        self.clock += 1;
        self.bytes += size;
        self.entries.insert(key, (blocks, self.clock));
        self.order.push_back((key, self.clock));
        self.compact();
    }

    fn compact(&mut self) {
        if self.order.len() > 2 * self.entries.len() + 64 {
            let entries = &self.entries;
            self.order
                .retain(|(key, stamp)| entries.get(key).is_some_and(|(_, used)| used == stamp));
        }
    }
}

#[derive(Clone)]
pub(super) struct LeafHashPool {
    pub(super) jobs: Arc<Semaphore>,
    pub(super) cache: Arc<Mutex<LeafHashCache>>,
    limiter: Throttle,
    pub(super) reads: Arc<RateLimiter>,
}

impl LeafHashPool {
    pub(super) fn new(jobs: usize, limiter: Throttle) -> Self {
        Self {
            jobs: Arc::new(Semaphore::new(jobs)),
            cache: Arc::new(Mutex::new(LeafHashCache::default())),
            limiter,
            reads: Arc::new(RateLimiter::new(LEAF_HASH_READ_BPS)),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct LeafHashRequest {
    pub(super) pieces_root: [u8; 32],
    pub(super) index: u32,
    pub(super) length: u32,
    pub(super) proof_layers: u32,
}

impl LeafHashRequest {
    fn reject(self) -> Message {
        Message::HashReject {
            pieces_root: self.pieces_root,
            base_layer: 0,
            index: self.index,
            length: self.length,
            proof_layers: self.proof_layers,
        }
    }
}

pub(super) fn v2_file_offset(
    tables: &[MerkleProofTable],
    layout: &FileSet,
    root: crate::core::Id32,
) -> Option<(usize, u64)> {
    let k = tables.iter().position(|t| t.file_root == root)?;
    let file = layout
        .files()
        .iter()
        .filter(|f| !f.padding && f.length > 0)
        .nth(k)?;
    let table = &tables[k];
    (file.length == table.file_length && file.offset.is_multiple_of(table.piece_length as u64))
        .then_some((k, file.offset))
}

pub(super) fn serve_leaf_hash_request(
    request: LeafHashRequest,
    tables: Option<&Arc<Vec<MerkleProofTable>>>,
    pool: &LeafHashPool,
    peer_slots: &Arc<Semaphore>,
    storage: &Arc<FilesystemStorage>,
    piece_tracker: &PieceTracker,
    cmd_tx: mpsc::Sender<PeerCommand>,
) {
    let lengths = piece_tracker.lengths();
    let plan = (|| {
        let tables = tables?;
        let (k, file_offset) = v2_file_offset(
            tables,
            storage.layout(),
            crate::core::Id32(request.pieces_root),
        )?;
        let table = &tables[k];
        let pieces =
            table.leaf_request_pieces(request.index, request.length, request.proof_layers)?;
        let first_global = (file_offset / table.piece_length as u64) as u32;
        let all_local = pieces.iter().all(|p| {
            lengths
                .validate_piece(first_global + p)
                .is_ok_and(|vpi| piece_tracker.has_local(vpi))
        });
        all_local.then(|| (Arc::clone(tables), k, file_offset, pieces))
    })();
    let peer_permit = plan
        .as_ref()
        .and_then(|_| Arc::clone(peer_slots).try_acquire_owned().ok());
    let (Some((tables, k, file_offset, pieces)), Some(peer_permit)) = (plan, peer_permit) else {
        let _ = cmd_tx.try_send(PeerCommand::Send(request.reject()));
        return;
    };
    let storage = Arc::clone(storage);
    let pool = pool.clone();
    tokio::spawn(async move {
        let _peer_permit = peer_permit;
        let table = &tables[k];
        let mut piece_blocks = HashMap::with_capacity(pieces.len());
        let mut missing = Vec::new();
        {
            let mut cache = pool.cache.lock();
            for p in pieces {
                match cache.get((k, p)) {
                    Some(blocks) => {
                        piece_blocks.insert(p, blocks);
                    }
                    None => missing.push(p),
                }
            }
        }
        if !missing.is_empty() {
            let loaded: Option<Vec<(u32, LeafBlocks)>> = 'load: {
                let Ok(_permit) = Arc::clone(&pool.jobs).acquire_owned().await else {
                    return;
                };
                if cmd_tx.is_closed() {
                    return;
                }
                let mut loaded = Vec::with_capacity(missing.len());
                for p in missing {
                    let cached = pool.cache.lock().get((k, p));
                    let blocks = match cached {
                        Some(blocks) => blocks,
                        None => {
                            let start = p as u64 * table.piece_length as u64;
                            let len =
                                (table.file_length - start).min(table.piece_length as u64) as usize;
                            pool.reads.acquire(len).await;
                            let Ok(data) = storage.read_owned(file_offset + start, len).await
                            else {
                                break 'load None;
                            };
                            let blocks = tokio::task::spawn_blocking(move || {
                                data.chunks(crate::core::merkle::BLOCK_SIZE as usize)
                                    .map(crate::core::merkle::hash_block)
                                    .collect::<Vec<_>>()
                            })
                            .await
                            .unwrap_or_default();
                            let blocks: LeafBlocks = Arc::from(blocks);
                            pool.cache.lock().insert((k, p), Arc::clone(&blocks));
                            blocks
                        }
                    };
                    loaded.push((p, blocks));
                }
                Some(loaded)
            };
            let Some(loaded) = loaded else {
                let _ = cmd_tx.send(PeerCommand::Send(request.reject())).await;
                return;
            };
            piece_blocks.extend(loaded);
        }
        let message = match table.answer_leaf_request(
            request.index,
            request.length,
            request.proof_layers,
            &piece_blocks,
        ) {
            Some(hashes) => {
                pool.limiter.acquire(hashes.len()).await;
                Message::Hashes {
                    pieces_root: request.pieces_root,
                    base_layer: 0,
                    index: request.index,
                    length: request.length,
                    proof_layers: request.proof_layers,
                    hashes: Bytes::from(hashes),
                }
            }
            None => request.reject(),
        };
        let _ = cmd_tx.send(PeerCommand::Send(message)).await;
    });
}

pub(super) fn build_hash_response(
    tables: Option<&[MerkleProofTable]>,
    pieces_root: [u8; 32],
    base_layer: u32,
    index: u32,
    length: u32,
    proof_layers: u32,
) -> Message {
    let reject = || Message::HashReject {
        pieces_root,
        base_layer,
        index,
        length,
        proof_layers,
    };

    let Some(tables) = tables else {
        return reject();
    };

    let root = crate::core::Id32(pieces_root);
    let Some(table) = tables.iter().find(|t| t.file_root == root) else {
        return reject();
    };
    let Some(payload) = table.hashes_for_request(base_layer, index, length, proof_layers) else {
        return reject();
    };
    Message::Hashes {
        pieces_root,
        base_layer,
        index,
        length,
        proof_layers,
        hashes: bytes::Bytes::from(payload),
    }
}
