use super::*;

pub(super) struct PieceAssembly {
    pub(super) buf: Vec<u8>,
    pub(super) sources: Vec<Option<ChunkSource>>,
    pub(super) completed: bool,
}

pub(super) struct Pieces {
    pub(super) lengths: Lengths,
    pub(super) tracker: PieceTracker,
    pub(super) chunks: ChunkTracker,
    pub(super) assemblies: HashMap<u32, PieceAssembly>,
    pub(super) disk: DiskQueue,
    pub(super) corruption: CorruptionTracker,
    pub(super) webseed_inflight: HashSet<u32>,
}

impl Pieces {
    pub(super) fn new(
        lengths: Lengths,
        layout: &FileSet,
        only_files: Option<&[usize]>,
        ban_after: Option<u8>,
    ) -> Self {
        let mut pieces = Self {
            lengths,
            tracker: PieceTracker::new(lengths),
            chunks: ChunkTracker::new(lengths),
            assemblies: HashMap::new(),
            disk: DiskQueue::new(disk_queue_limit(lengths.piece_length())),
            corruption: CorruptionTracker::new(ban_after),
            webseed_inflight: HashSet::new(),
        };
        pieces.reset(layout, only_files);
        pieces
    }

    // Everything counts as missing again, for a new check of the files
    pub(super) fn reset(&mut self, layout: &FileSet, only_files: Option<&[usize]>) {
        self.tracker = PieceTracker::new(self.lengths).with_order_salt(rand::rng().random::<u64>());
        self.tracker
            .set_wanted(wanted_pieces(layout, &self.lengths, only_files));
        self.chunks = ChunkTracker::new(self.lengths).with_padding(layout.padding_ranges());
        self.assemblies.clear();
    }

    pub(super) fn can_request(&self) -> bool {
        !self.disk.is_full()
    }

    pub(super) fn drive_all(&mut self, peers: &mut HashMap<u32, Peer>) {
        if self.can_request() {
            drive_requests(
                peers,
                &mut self.tracker,
                &mut self.chunks,
                &self.webseed_inflight,
            );
        }
    }

    pub(super) fn release_peer(&mut self, pid: u32, bitfield: &[u8]) {
        self.tracker.remove_peer_bitfield(bitfield);
        for piece_idx in self.chunks.release_peer(pid) {
            if let Ok(vpi) = self.lengths.validate_piece(piece_idx) {
                self.tracker.clear_in_flight(vpi);
            }
            let should_drop = self.assemblies.get(&piece_idx).is_none_or(|a| {
                a.sources
                    .iter()
                    .flatten()
                    .all(|source| *source == ChunkSource::Padding)
            });
            if should_drop {
                self.assemblies.remove(&piece_idx);
            }
        }
    }

    pub(super) fn release_webseed_inflight(&mut self) {
        for idx in self.webseed_inflight.drain() {
            if let Ok(vpi) = self.lengths.validate_piece(idx) {
                self.tracker.clear_in_flight(vpi);
            }
        }
    }

    pub(super) fn accept_block(
        &mut self,
        vpi: crate::core::ValidPieceIndex,
        begin: u32,
        data: &[u8],
        source: IpAddr,
    ) -> bool {
        let chunk_index = (begin / crate::core::CHUNK_SIZE) as usize;
        let piece_len = self.lengths.piece_length_of(vpi);
        let chunks = &self.chunks;
        let assembly = self
            .assemblies
            .entry(vpi.get())
            .or_insert_with(|| PieceAssembly {
                buf: vec![0u8; piece_len as usize],
                sources: chunks
                    .padding_chunks(vpi)
                    .into_iter()
                    .map(|pad| pad.then_some(ChunkSource::Padding))
                    .collect(),
                completed: false,
            });
        let start = begin as usize;
        let end = start + data.len();
        let accepted = !assembly.completed
            && end <= assembly.buf.len()
            && matches!(assembly.sources.get(chunk_index), Some(None));
        if accepted {
            assembly.sources[chunk_index] = Some(ChunkSource::Peer(source));
            assembly.buf[start..end].copy_from_slice(data);
        }
        accepted
    }

    pub(super) fn check_piece(
        &mut self,
        vpi: crate::core::ValidPieceIndex,
        storage: &Arc<FilesystemStorage>,
        verifier: &PieceVerifier,
    ) {
        let index = vpi.get();
        let Some(assembly) = self.assemblies.get_mut(&index) else {
            return;
        };
        if assembly.completed {
            return;
        }
        if assembly.sources.iter().any(Option::is_none) {
            self.assemblies.remove(&index);
            self.chunks.reset_piece(vpi);
            self.tracker.clear_in_flight(vpi);
            return;
        }
        assembly.completed = true;
        let mut contributors: Vec<IpAddr> = assembly
            .sources
            .iter()
            .flatten()
            .filter_map(|source| source.peer())
            .collect();
        contributors.sort_unstable();
        contributors.dedup();
        let copies = self.corruption.copies_handle();
        let sources = if copies.is_some() {
            assembly.sources.clone()
        } else {
            Vec::new()
        };
        let buf = std::mem::take(&mut assembly.buf);
        let offset = self.lengths.piece_offset(vpi);
        let storage = storage.clone();
        let verifier = verifier.clone();
        self.disk
            .spawn(u64::from(self.lengths.piece_length_of(vpi)), async move {
                let buf: Bytes = buf.into();
                let to_check = buf.clone();
                let prior = copies.as_ref().and_then(|copies| copies.lock().get(index));
                let multi_source = contributors.len() > 1;
                let (verify_ok, hash_conflict, digests) = tokio::task::spawn_blocking(move || {
                    let verdict = verifier.verify(index, &to_check);
                    let ok = verdict.is_ok();
                    let conflict = matches!(verdict, Err(VerifyError::InconsistentHashes));
                    let wanted = if ok {
                        prior.is_some()
                    } else {
                        multi_source && !conflict
                    };
                    let digests =
                        (wanted && !sources.is_empty()).then(|| chunk_digests(&to_check, &sources));
                    (ok, conflict, digests.map(|d| (d, prior)))
                })
                .await
                .unwrap_or((false, false, None));
                let mut failed_copy = None;
                let mut culprits = Vec::new();
                if let Some((digests, prior)) = digests {
                    match (verify_ok, prior) {
                        (true, Some(prior)) => culprits = differing_sources(&prior, &digests),
                        (false, _) => failed_copy = Some(Arc::new(digests)),
                        _ => {}
                    }
                }
                let write_error = if verify_ok {
                    storage
                        .write_at_owned(offset, buf)
                        .await
                        .err()
                        .map(|e| e.to_string())
                } else {
                    None
                };
                VerifyResult {
                    piece_index: index,
                    write_error,
                    verify_ok,
                    from_webseed: false,
                    hash_conflict,
                    contributors,
                    failed_copy,
                    culprits,
                }
            });
    }
}
