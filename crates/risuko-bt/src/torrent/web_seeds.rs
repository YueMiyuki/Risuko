use super::*;

pub(super) struct WebSeedBatchResult {
    pub(super) generation: u64,
    pub(super) pieces: Vec<VerifyResult>,
}

#[derive(Clone)]
pub(super) struct WebSeedContext {
    client: risuko_http::Client,
    bases: Arc<Vec<String>>,
    disabled: Arc<Mutex<HashSet<usize>>>,
    disabled_files: Arc<Mutex<HashSet<(usize, usize)>>>,
    backoff: Arc<Mutex<HashMap<usize, (u32, Instant)>>>,
    meta: Arc<TorrentMeta>,
    storage: Arc<FilesystemStorage>,
    verifier: PieceVerifier,
    lengths: Lengths,
    generation: GenerationToken,
    throttle: Throttle,
}

impl WebSeedContext {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        client: risuko_http::Client,
        bases: Vec<String>,
        meta: Arc<TorrentMeta>,
        storage: Arc<FilesystemStorage>,
        verifier: PieceVerifier,
        lengths: Lengths,
        generation: GenerationToken,
        throttle: Throttle,
    ) -> Self {
        Self {
            client,
            bases: Arc::new(bases),
            disabled: Default::default(),
            disabled_files: Default::default(),
            backoff: Default::default(),
            meta,
            storage,
            verifier,
            lengths,
            generation,
            throttle,
        }
    }

    pub(super) fn mirror_usable(&self, idx: usize) -> bool {
        !self.disabled.lock().contains(&idx)
            && self
                .backoff
                .lock()
                .get(&idx)
                .is_none_or(|&(_, retry_at)| Instant::now() >= retry_at)
    }

    fn has_available_mirror(&self) -> bool {
        (0..self.bases.len()).any(|idx| self.mirror_usable(idx))
    }

    fn disable(&self, idx: usize) {
        self.disabled.lock().insert(idx);
    }

    fn disable_file(&self, idx: usize, file: usize) {
        self.disabled_files.lock().insert((idx, file));
    }

    fn range_servable(&self, offset: u64, len: u64) -> bool {
        let disabled = self.disabled_files.lock();
        if disabled.is_empty() {
            return true;
        }
        let layout = self.storage.layout();
        let files: Vec<usize> = layout
            .spans_for(offset, len)
            .map(|span| span.file_index)
            .filter(|&file| !layout.files()[file].padding)
            .collect();
        (0..self.bases.len()).any(|mirror| {
            self.mirror_usable(mirror)
                && files
                    .iter()
                    .all(|&file| !disabled.contains(&(mirror, file)))
        })
    }

    pub(super) fn pieces_servable(&self, pieces: &[u32]) -> bool {
        let (Some(&first), Some(&last)) = (pieces.first(), pieces.last()) else {
            return false;
        };
        let (Ok(first), Ok(last)) = (
            self.lengths.validate_piece(first),
            self.lengths.validate_piece(last),
        ) else {
            return false;
        };
        let offset = self.lengths.piece_offset(first);
        let end = self.lengths.piece_offset(last) + u64::from(self.lengths.piece_length_of(last));
        self.range_servable(offset, end - offset)
    }

    fn back_off(&self, idx: usize) {
        let mut backoff = self.backoff.lock();
        if backoff
            .get(&idx)
            .is_some_and(|&(_, retry_at)| Instant::now() < retry_at)
        {
            return;
        }
        let streak = backoff
            .get(&idx)
            .map_or(1, |&(streak, _)| streak.saturating_add(1));
        let delay = WEBSEED_RETRY_BASE
            .saturating_mul(1u32 << (streak - 1).min(7))
            .min(WEBSEED_RETRY_MAX);
        backoff.insert(idx, (streak, Instant::now() + delay));
    }

    fn mirror_succeeded(&self, idx: usize) {
        self.backoff.lock().remove(&idx);
    }
}

pub(super) fn build_webseed_client(
    proxy: Option<&risuko_http::ProxyConnector>,
) -> Result<risuko_http::Client, String> {
    let builder = risuko_http::Client::builder()
        .timeout(WEBSEED_TIMEOUT)
        .connect_timeout(Duration::from_secs(8))
        .redirect(crate::webseed::redirect_policy())
        .pool_max_idle_per_host(WEBSEED_MAX_WORKERS)
        .http1_only(true);
    #[cfg(not(test))]
    let builder = builder.direct_address_filter(crate::webseed::is_allowed_destination);
    let mut builder = builder.gzip(false).deflate(false);
    if let Some(proxy) = proxy {
        if let Some(route) = proxy.proxy() {
            builder = builder.proxy(route.clone());
        }
        if let Some(bypass) = proxy.no_proxy() {
            builder = builder.no_proxy(bypass.clone());
        }
    }
    builder.build().map_err(|e| e.to_string())
}

pub(super) fn webseed_piece_spans(
    layout: &FileSet,
    offset: u64,
    len: u64,
) -> Vec<(usize, u64, u64)> {
    layout
        .spans_for(offset, len)
        .map(|span| (span.file_index, span.file_offset, span.len))
        .collect()
}

fn webseed_failed_batch(generation: u64, piece_indices: &[u32]) -> WebSeedBatchResult {
    WebSeedBatchResult {
        generation,
        pieces: piece_indices
            .iter()
            .copied()
            .map(|piece_index| VerifyResult {
                piece_index,
                from_webseed: true,
                ..Default::default()
            })
            .collect(),
    }
}

pub(super) async fn fetch_webseed_batch(
    ctx: WebSeedContext,
    piece_indices: Vec<u32>,
) -> WebSeedBatchResult {
    let generation = ctx.generation.current();
    let Some(&first_index) = piece_indices.first() else {
        return WebSeedBatchResult {
            generation,
            pieces: Vec::new(),
        };
    };
    let Some(&last_index) = piece_indices.last() else {
        return WebSeedBatchResult {
            generation,
            pieces: Vec::new(),
        };
    };
    let Ok(first) = ctx.lengths.validate_piece(first_index) else {
        return webseed_failed_batch(generation, &piece_indices);
    };
    let Ok(last) = ctx.lengths.validate_piece(last_index) else {
        return webseed_failed_batch(generation, &piece_indices);
    };
    if piece_indices
        .windows(2)
        .any(|pair| pair[1] != pair[0].saturating_add(1))
    {
        return webseed_failed_batch(generation, &piece_indices);
    }

    let offset = ctx.lengths.piece_offset(first);
    let batch_len = ctx
        .lengths
        .piece_offset(last)
        .saturating_add(ctx.lengths.piece_length_of(last) as u64)
        .saturating_sub(offset);
    let layout = ctx.storage.layout();
    let info = &ctx.meta.info;
    let spans = webseed_piece_spans(layout, offset, batch_len);
    if spans.is_empty() {
        return webseed_failed_batch(generation, &piece_indices);
    }
    let direct = matches!(
        spans.as_slice(),
        [(file, _, len)] if !layout.files()[*file].padding && *len <= WEBSEED_MAX_RANGE_BYTES
    );
    let mirrors = ctx.bases.len();
    let first_mirror = first_index as usize % mirrors.max(1);
    for mirror_idx in (0..mirrors).map(|k| (first_mirror + k) % mirrors) {
        if !ctx.mirror_usable(mirror_idx) {
            continue;
        }
        let missing_file = {
            let disabled = ctx.disabled_files.lock();
            spans.iter().any(|(file, _, _)| {
                !layout.files()[*file].padding && disabled.contains(&(mirror_idx, *file))
            })
        };
        if missing_file {
            continue;
        }
        let mut batch = BytesMut::zeroed(if direct { 0 } else { batch_len as usize });
        let mut whole = None;
        let mut cursor = 0usize;
        let mut mirror_ok = true;
        for (file_idx, file_offset, span_len) in &spans {
            let file = &layout.files()[*file_idx];
            if file.padding {
                cursor = cursor.saturating_add(*span_len as usize);
                continue;
            }
            let url = match crate::webseed::build_file_url(
                &ctx.bases[mirror_idx],
                &info.name,
                &info.files[*file_idx].path,
                info.single_file_mode,
            ) {
                Ok(url) => url,
                Err(_) => {
                    ctx.disable(mirror_idx);
                    mirror_ok = false;
                    break;
                }
            };
            let mut span_cursor = 0u64;
            while span_cursor < *span_len {
                let request_len = (*span_len - span_cursor).min(WEBSEED_MAX_RANGE_BYTES);
                let Some(start) = file_offset.checked_add(span_cursor) else {
                    ctx.disable(mirror_idx);
                    mirror_ok = false;
                    break;
                };
                let requested = match crate::webseed::validate_range(
                    start,
                    start + request_len - 1,
                    file.length,
                    WEBSEED_MAX_RANGE_BYTES,
                ) {
                    Ok(requested) => requested,
                    Err(_) => {
                        ctx.disable(mirror_idx);
                        mirror_ok = false;
                        break;
                    }
                };
                let mut fetched = None;
                for attempt in 0..3u32 {
                    match crate::webseed::fetch_range_response(
                        &ctx.client,
                        &url,
                        requested,
                        WEBSEED_MAX_RANGE_BYTES,
                        &ctx.throttle,
                    )
                    .await
                    {
                        Ok(body) => {
                            fetched = Some(body);
                            break;
                        }
                        Err(crate::webseed::WebSeedError::UnexpectedStatus(404 | 410 | 416)) => {
                            ctx.disable_file(mirror_idx, *file_idx);
                            mirror_ok = false;
                            break;
                        }
                        Err(crate::webseed::WebSeedError::UnexpectedStatus(status))
                            if crate::webseed::is_retryable_status(status) =>
                        {
                            if attempt == 2 {
                                ctx.back_off(mirror_idx);
                                mirror_ok = false;
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(100 * (attempt + 1) as u64))
                                .await;
                        }
                        Err(crate::webseed::WebSeedError::Http(_)) => {
                            if attempt == 2 {
                                ctx.back_off(mirror_idx);
                                mirror_ok = false;
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(100 * (attempt + 1) as u64))
                                .await;
                        }
                        Err(crate::webseed::WebSeedError::BodyTooSlow) => {
                            ctx.back_off(mirror_idx);
                            mirror_ok = false;
                            break;
                        }
                        Err(_) => {
                            ctx.disable(mirror_idx);
                            mirror_ok = false;
                            break;
                        }
                    }
                }
                let Some(bytes) = fetched else {
                    break;
                };
                let end_cursor = cursor.saturating_add(bytes.len());
                if end_cursor as u64 > batch_len || bytes.len() as u64 != request_len {
                    ctx.disable(mirror_idx);
                    mirror_ok = false;
                    break;
                }
                if direct {
                    whole = Some(bytes);
                } else {
                    batch[cursor..end_cursor].copy_from_slice(&bytes);
                }
                cursor = end_cursor;
                span_cursor += request_len;
            }
            if !mirror_ok || span_cursor != *span_len {
                break;
            }
        }
        if !mirror_ok || cursor as u64 != batch_len {
            continue;
        }
        ctx.mirror_succeeded(mirror_idx);

        let batch = whole.unwrap_or_else(|| batch.freeze());
        let mut pieces = Vec::with_capacity(piece_indices.len());
        let mut piece_cursor = 0usize;
        for &piece_index in &piece_indices {
            let Ok(vpi) = ctx.lengths.validate_piece(piece_index) else {
                break;
            };
            let piece_len = ctx.lengths.piece_length_of(vpi) as usize;
            let end = piece_cursor.saturating_add(piece_len);
            if end > batch.len() {
                break;
            }
            let piece = batch.slice(piece_cursor..end);
            let to_check = piece.clone();
            let verifier = ctx.verifier.clone();
            let verdict =
                tokio::task::spawn_blocking(move || verifier.verify(piece_index, &to_check))
                    .await
                    .unwrap_or(Err(VerifyError::HashMismatch));
            if matches!(verdict, Err(VerifyError::InconsistentHashes)) {
                pieces.push(VerifyResult {
                    piece_index,
                    from_webseed: true,
                    hash_conflict: true,
                    ..Default::default()
                });
                break;
            }
            if verdict.is_err() {
                ctx.disable(mirror_idx);
                break;
            }
            let write_error = ctx
                .storage
                .write_at_owned(ctx.lengths.piece_offset(vpi), piece)
                .await
                .err()
                .map(|e| e.to_string());
            let failed = write_error.is_some();
            pieces.push(VerifyResult {
                piece_index,
                verify_ok: !failed,
                write_error,
                from_webseed: true,
                ..Default::default()
            });
            if failed {
                break;
            }
            piece_cursor = end;
        }
        if pieces.is_empty() {
            continue;
        }
        let mut rest = webseed_failed_batch(generation, &piece_indices[pieces.len()..]).pieces;
        pieces.append(&mut rest);
        return WebSeedBatchResult { generation, pieces };
    }
    webseed_failed_batch(generation, &piece_indices)
}

pub(super) fn schedule_webseed_workers(
    tasks: &mut tokio::task::JoinSet<WebSeedBatchResult>,
    inflight: &mut HashSet<u32>,
    piece_tracker: &mut PieceTracker,
    chunk_tracker: &ChunkTracker,
    ctx: &WebSeedContext,
    halted: bool,
) {
    if halted || tasks.len() >= WEBSEED_MAX_WORKERS || !ctx.has_available_mirror() {
        return;
    }
    let per_job = webseed_pieces_per_job(ctx.lengths.piece_length());
    let slots = WEBSEED_MAX_WORKERS.saturating_sub(tasks.len());
    let mut batches: Vec<Vec<u32>> = Vec::with_capacity(slots);
    let mut current: Vec<u32> = Vec::with_capacity(per_job);
    for piece in piece_tracker.missing_pieces_iter() {
        let index = piece.get();
        if inflight.contains(&index)
            || chunk_tracker.has_live_requests(index)
            || !ctx.pieces_servable(&[index])
        {
            continue;
        }
        let contiguous = current
            .last()
            .is_some_and(|&prev| index == prev.saturating_add(1));
        if !current.is_empty() && (!contiguous || current.len() >= per_job) {
            batches.push(std::mem::take(&mut current));
            if batches.len() >= slots {
                break;
            }
        }
        current.push(index);
    }
    if !current.is_empty() && batches.len() < slots {
        batches.push(current);
    }
    for batch in batches {
        if tasks.len() >= WEBSEED_MAX_WORKERS {
            break;
        }
        let batch = if ctx.pieces_servable(&batch) {
            batch
        } else {
            batch.into_iter().take(1).collect()
        };
        for piece_index in &batch {
            let Ok(vpi) = ctx.lengths.validate_piece(*piece_index) else {
                continue;
            };
            inflight.insert(*piece_index);
            piece_tracker.mark_in_flight(vpi);
        }
        let worker_ctx = ctx.clone();
        tasks.spawn(async move { fetch_webseed_batch(worker_ctx, batch).await });
    }
}

fn webseed_pieces_per_job(piece_length: u32) -> usize {
    ((WEBSEED_MAX_RANGE_BYTES / u64::from(piece_length).max(1)) as usize)
        .clamp(1, WEBSEED_MAX_PIECES_PER_JOB)
}

#[cfg(test)]
pub(super) fn contiguous_webseed_batches(candidates: &[u32], max_pieces: usize) -> Vec<Vec<u32>> {
    let mut batches = Vec::new();
    let mut batch = Vec::new();
    for &piece in candidates {
        let adjacent = batch
            .last()
            .is_some_and(|previous: &u32| piece == previous.saturating_add(1));
        if !batch.is_empty() && (!adjacent || batch.len() == max_pieces.max(1)) {
            batches.push(std::mem::take(&mut batch));
        }
        batch.push(piece);
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}
