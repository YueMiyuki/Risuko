use super::*;

pub(super) async fn run_multi_chunk(
    client: &Client,
    uris: &[String],
    strategy: super::uri_selector::Strategy,
    max_conn_per_server: usize,
    part_path: &Path,
    content_length: u64,
    split: usize,
    mirror_headers: &[HeaderMap],
    total: Arc<AtomicU64>,
    completed: Arc<AtomicU64>,
    speed: Arc<AtomicU64>,
    cancel_token: CancellationToken,
    filename: &str,
    dir_path: &Path,
    throttle: Throttle,
    expected_etag: Option<String>,
    expected_last_modified: Option<String>,
    validator_origin: Option<String>,
    chunk_completed: &[Arc<AtomicU64>],
    stall: StallWatchdog,
    falloc_mode: super::falloc::Mode,
    max_retries: u32,
    auto_rename: bool,
    idle_timeout: Option<std::time::Duration>,
    probed_url: Option<(String, String)>,
    integrity: (
        &Option<super::hasher::PieceChecksums>,
        &Option<super::hasher::WholeChecksum>,
    ),
    tracker: &MirrorTracker,
) -> Result<PathBuf, String> {
    total.store(content_length, Ordering::Relaxed);

    let pieced = chunk_meta_path(part_path).exists();
    let resumed_meta = load_piece_meta(
        part_path,
        content_length,
        &expected_etag,
        &expected_last_modified,
        &validator_origin,
    );
    let (meta_etag, meta_last_modified, meta_origin) = match &resumed_meta {
        Some(meta) if meta.validated_elsewhere(&validator_origin) => (
            meta.etag.clone(),
            meta.last_modified.clone(),
            meta.origin.clone(),
        ),
        _ => (
            expected_etag.clone(),
            expected_last_modified.clone(),
            validator_origin,
        ),
    };
    let piece_size = resumed_meta
        .as_ref()
        .map(|m| u64::from(m.piece_size))
        .unwrap_or_else(|| choose_piece_size(content_length, split));
    let queue = Arc::new(PieceQueue::with_piece_size(content_length, piece_size));
    tracing::info!(
        "Multi-piece download: {} pieces ({} KiB each), {} workers, {} bytes total",
        queue.pieces.len(),
        piece_size / 1024,
        split,
        content_length
    );

    let mut total_resumed: u64 = 0;
    if let Some(meta) = resumed_meta {
        for pp in &meta.pieces {
            if let Some(p) = queue.pieces.get(pp.i as usize) {
                let c = std::cmp::min(pp.c, p.length);
                p.completed.store(c, Ordering::Relaxed);
                total_resumed += c as u64;
                if c == p.length {
                    queue.complete(pp.i as usize);
                }
            }
        }
        tracing::info!("Resuming multi-piece download: {total_resumed}/{content_length} bytes");
    }
    completed.store(total_resumed, Ordering::Relaxed);
    for cc in chunk_completed {
        cc.store(0, Ordering::Relaxed);
    }

    let file = {
        let f = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(part_path)
            .map_err(|e| format!("Failed to create file: {e}"))?;
        let meta = snapshot_piece_meta(
            &queue,
            content_length,
            &meta_etag,
            &meta_last_modified,
            &meta_origin,
        );
        let part = part_path.to_path_buf();
        let f = tokio::task::spawn_blocking(move || {
            preallocate_part(&f, &part, &meta, pieced, |f| {
                super::falloc::allocate(f, content_length, falloc_mode)
            })
            .map(|_| f)
        })
        .await
        .map_err(|e| format!("pre-allocation task failed: {e}"))?
        .map_err(|e| format!("Failed to pre-allocate file: {e}"))?;
        resume_meta::delete(part_path);
        Arc::new(f)
    };

    let speed_cancel = cancel_token.clone();
    let speed_completed = completed.clone();
    let speed_val = speed.clone();
    let speed_total = total.clone();
    let speed_stall = stall.clone();
    let speed_task = tokio::spawn(async move {
        run_speed_tracker(
            speed_completed,
            speed_val,
            speed_total,
            speed_cancel,
            speed_stall,
        )
        .await;
    });

    let save_part = part_path.to_path_buf();
    let save_file = Arc::clone(&file);
    let save_queue = Arc::clone(&queue);
    let save_etag = meta_etag.clone();
    let save_lm = meta_last_modified.clone();
    let save_origin = meta_origin.clone();
    let save_cancel = cancel_token.clone();
    let save_stop = CancellationToken::new();
    let save_stop_rx = save_stop.clone();
    let save_completed = completed.clone();
    let save_task = tokio::spawn(async move {
        let mut last_saved = save_completed.load(Ordering::Relaxed);
        let mut tick = tokio::time::interval(META_SAVE_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.tick().await;
        loop {
            tokio::select! {
                _ = save_cancel.cancelled() => break,
                _ = save_stop_rx.cancelled() => break,
                _ = tick.tick() => {
                    let now = save_completed.load(Ordering::Relaxed);
                    if now == last_saved {
                        continue;
                    }
                    last_saved = now;
                    let (part, file, queue, etag, lm, origin) = (
                        save_part.clone(),
                        Arc::clone(&save_file),
                        Arc::clone(&save_queue),
                        save_etag.clone(),
                        save_lm.clone(),
                        save_origin.clone(),
                    );
                    let _ = tokio::task::spawn_blocking(move || {
                        let meta =
                            snapshot_piece_meta(&queue, content_length, &etag, &lm, &origin);
                        if risuko_util::sync_data(&file).is_err() {
                            return;
                        }
                        let _ = write_piece_meta(&part, &meta);
                    })
                    .await;
                }
            }
        }
    });

    let multi_mirror = uris.len() > 1;
    let mut pool = MirrorPool::new(uris.to_vec(), strategy, max_conn_per_server, probed_url);
    pool.throttle = throttle.clone();
    let pool = Arc::new(pool);
    let worker_token = cancel_token.child_token();
    let _tracked = tracker.attach(Arc::clone(&pool));
    let mirror_headers = Arc::new(mirror_headers.to_vec());
    let piece_etag = if multi_mirror {
        None
    } else {
        expected_etag.clone()
    };
    let piece_last_modified = if multi_mirror {
        None
    } else {
        expected_last_modified.clone()
    };
    let expected_total = Some(content_length);
    let effective_workers = split
        .min(max_conn_per_server.saturating_mul(pool.distinct_endpoints()))
        .max(1);
    let single_endpoint = pool.distinct_endpoints() == 1 && effective_workers > 1;
    let balancer = (pool.rebalance || single_endpoint).then(|| {
        let pool = Arc::clone(&pool);
        let stop = worker_token.clone();
        let client = client.clone();
        let mirror_headers = Arc::clone(&mirror_headers);
        let queue = Arc::clone(&queue);
        let etag = piece_etag.clone();
        let last_modified = piece_last_modified.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(RECLAIM_CHECK_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let rebalance = async {
                loop {
                    tick.tick().await;
                    pool.rebalance_tick();
                    if !single_endpoint {
                        continue;
                    }
                    for lagging in pool.lagging_leases(std::time::Instant::now()) {
                        let headers = mirror_headers
                            .get(lagging.mirror)
                            .or_else(|| mirror_headers.first());
                        let Some(headers) = headers else { continue };
                        let (uri, headers, _) = pool.target(lagging.mirror, headers);
                        let offset = queue.pieces[lagging.piece].offset;
                        // An expired link refuses new requests but keeps serving the open ones
                        let accepted = accepts_new_ranges(
                            &client,
                            &uri,
                            &headers,
                            offset,
                            etag.as_deref(),
                            last_modified.as_deref(),
                        );
                        match accepted.await {
                            Some(true) => pool.stop_lease(&lagging),
                            Some(false) => {}
                            None => pool.recheck_lease(&lagging),
                        }
                    }
                }
            };
            tokio::select! {
                _ = stop.cancelled() => {}
                () = rebalance => {}
            }
        })
    });

    let mut workers = futures_util::stream::FuturesUnordered::new();
    for w in 0..effective_workers {
        let client = client.clone();
        let pool = Arc::clone(&pool);
        let mirror_headers = Arc::clone(&mirror_headers);
        let file = Arc::clone(&file);
        let queue = Arc::clone(&queue);
        let completed = Arc::clone(&completed);
        let cancel_token = worker_token.clone();
        let throttle = throttle.clone();
        let etag = piece_etag.clone();
        let lm = piece_last_modified.clone();
        let wc = chunk_completed.get(w).cloned();

        workers.push(tokio::spawn(async move {
            piece_worker(
                w,
                &client,
                pool,
                &mirror_headers,
                file,
                queue,
                completed,
                cancel_token,
                throttle,
                etag,
                lm,
                expected_total,
                wc,
                max_retries,
                idle_timeout,
            )
            .await
        }));
    }

    let mut errors = Vec::new();
    while let Some(result) = workers.next().await {
        match result {
            Ok(Ok(())) => {}
            Ok(Err(e)) => errors.push(e),
            Err(e) => errors.push(format!("Worker task panicked: {e}")),
        }
    }

    speed_task.abort();
    if let Some(balancer) = balancer {
        balancer.abort();
    }
    // Let the save task finish so no save lands after delete_chunk_meta below
    save_stop.cancel();
    let _ = save_task.await;
    speed.store(0, Ordering::Relaxed);

    if pool.changed.load(Ordering::Acquire) {
        let _ = fs::remove_file(part_path);
        delete_chunk_meta(part_path);
        return Err(format!(
            "Download will retry: {STALE_PART_REMOVED} (server file changed)"
        ));
    }

    if stall.flag.load(Ordering::Acquire) {
        let meta = snapshot_piece_meta(
            &queue,
            content_length,
            &meta_etag,
            &meta_last_modified,
            &meta_origin,
        );
        if sync_file(&file).await.is_ok() {
            let part = part_path.to_path_buf();
            let _ = tokio::task::spawn_blocking(move || write_piece_meta(&part, &meta)).await;
        }
        return Err(format!(
            "Download stalled: speed below {} B/s for {}s",
            stall.lowest_speed,
            stall.timeout.as_secs(),
        ));
    }

    if !errors.is_empty() {
        let meta = snapshot_piece_meta(
            &queue,
            content_length,
            &meta_etag,
            &meta_last_modified,
            &meta_origin,
        );
        if sync_file(&file).await.is_ok() {
            let part = part_path.to_path_buf();
            let _ = tokio::task::spawn_blocking(move || write_piece_meta(&part, &meta)).await;
        }

        if errors.iter().all(|e| e.contains("cancelled")) {
            return Err("Download cancelled".to_string());
        }
        if !queue.is_finished() {
            let real_errors: Vec<&String> =
                errors.iter().filter(|e| !e.contains("cancelled")).collect();
            if !real_errors.is_empty() {
                return Err(real_errors
                    .iter()
                    .map(|e| e.as_str())
                    .collect::<Vec<_>>()
                    .join("; "));
            }
        }
    }

    // Sync before deleting the sidecar; on failure abort so the sidecar survives
    if let Err(e) = sync_file(&file).await {
        return Err(format!("fsync before rename failed: {e}"));
    }
    // A pause from here on keeps the part, so the sidecar has to list every piece
    if integrity.0.is_some() || integrity.1.is_some() || cancel_token.is_cancelled() {
        let meta = snapshot_piece_meta(
            &queue,
            content_length,
            &meta_etag,
            &meta_last_modified,
            &meta_origin,
        );
        let part = part_path.to_path_buf();
        let _ = tokio::task::spawn_blocking(move || write_piece_meta(&part, &meta)).await;
    }
    if let Err(e) = verify_output(
        part_path,
        content_length,
        integrity.0,
        integrity.1,
        &cancel_token,
    )
    .await
    {
        if e != VERIFY_CANCELLED {
            delete_chunk_meta(part_path);
        }
        return Err(e);
    }
    if cancel_token.is_cancelled() {
        return Err(VERIFY_CANCELLED.to_string());
    }
    tracing::debug!("run_multi_chunk finalizing: part_path={part_path:?}, filename={filename:?}");
    let path = finalize_download(part_path, filename, dir_path, auto_rename)?;
    delete_chunk_meta(part_path);
    Ok(path)
}

fn http_error_status(error: &str) -> Option<u16> {
    error.strip_prefix("HTTP error: ")?.trim().parse().ok()
}

fn charge_retry_if_no_progress(retry_count: &mut u32, downloaded: u64) -> bool {
    if downloaded > 0 {
        *retry_count = 0;
        false
    } else {
        *retry_count = retry_count.saturating_add(1);
        true
    }
}

fn partial_error_backoff(error_streak: u32) -> std::time::Duration {
    PARTIAL_ERROR_BACKOFF_STEP
        .saturating_mul(error_streak.max(1))
        .min(PARTIAL_ERROR_BACKOFF_MAX)
}

#[allow(clippy::too_many_arguments)]
async fn piece_worker(
    worker_id: usize,
    client: &Client,
    pool: Arc<MirrorPool>,
    mirror_headers: &[HeaderMap],
    file: Arc<std::fs::File>,
    queue: Arc<PieceQueue>,
    completed: Arc<AtomicU64>,
    cancel_token: CancellationToken,
    throttle: Throttle,
    expected_etag: Option<String>,
    expected_last_modified: Option<String>,
    expected_total: Option<u64>,
    worker_completed: Option<Arc<AtomicU64>>,
    max_retries: u32,
    idle_timeout: Option<std::time::Duration>,
) -> Result<(), String> {
    let mut retry_count: u32 = 0;
    let mut source_error_streak: u32 = 0;
    loop {
        if cancel_token.is_cancelled() {
            return Err("Download cancelled".to_string());
        }

        let idx = match queue.claim_next() {
            Some(i) => i,
            None if queue.has_inflight() => {
                pool.endgame.store(true, Ordering::Release);
                pool.idle.fetch_add(1, Ordering::AcqRel);
                tokio::select! {
                    _ = cancel_token.cancelled() => return Err("Download cancelled".to_string()),
                    _ = queue.wait_for_change() => {}
                }
                pool.idle.fetch_sub(1, Ordering::AcqRel);
                continue;
            }
            None => return Ok(()),
        };

        let piece_offset = queue.pieces[idx].offset;
        let piece_length = queue.pieces[idx].length;
        let piece_completed = Arc::clone(&queue.pieces[idx].completed);

        let already = piece_completed.load(Ordering::Relaxed);
        if already >= piece_length {
            queue.complete(idx);
            continue;
        }

        let range = ChunkRange::new(
            piece_offset + already as u64,
            piece_offset + piece_length as u64 - 1,
        );

        let (mirror_idx, mirror_key) = loop {
            match pool.acquire() {
                Some(picked) => break picked,
                None => {
                    if !pool.has_live() {
                        queue.release(idx);
                        return Err(format!(
                            "Worker {worker_id}: all mirrors failed on piece {idx}"
                        ));
                    }
                    if cancel_token.is_cancelled() {
                        queue.release(idx);
                        return Err("Download cancelled".to_string());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        };
        let base_headers = match mirror_headers
            .get(mirror_idx)
            .or_else(|| mirror_headers.first())
        {
            Some(h) => h,
            None => {
                pool.release(&mirror_key);
                queue.release(idx);
                return Err(format!("Worker {worker_id}: no mirror headers available"));
            }
        };
        let (uri, headers, used_resolved) = pool.target(mirror_idx, base_headers);
        let headers = &headers;
        let started = std::time::Instant::now();
        let mut observed_url: Option<String> = None;
        let transfer = cancel_token.child_token();
        pool.lease(
            idx,
            PieceLease {
                mirror: mirror_idx,
                started,
                start_completed: already,
                length: piece_length,
                completed: Arc::clone(&piece_completed),
                stop: transfer.clone(),
                watch: None,
            },
        );

        let outcome = download_piece_stream(
            client,
            &uri,
            headers,
            range,
            &file,
            &completed,
            &transfer,
            &throttle,
            expected_etag.as_deref(),
            expected_last_modified.as_deref(),
            worker_completed.as_ref(),
            &piece_completed,
            expected_total,
            idle_timeout,
            &mut observed_url,
        )
        .await;
        pool.end_lease(idx);
        pool.release(&mirror_key);
        if !used_resolved {
            if let Some(final_url) = observed_url.as_deref() {
                pool.record_resolved(mirror_idx, final_url);
            }
        }

        let now_completed = piece_completed.load(Ordering::Relaxed);
        let downloaded = (now_completed as u64).saturating_sub(already as u64);

        if matches!(outcome, Err(PieceDownloadError::Cancelled)) && !cancel_token.is_cancelled() {
            if downloaded > 0 {
                pool.record_success(&mirror_key, downloaded, started.elapsed().as_secs_f64());
            }
            if now_completed >= piece_length {
                queue.complete(idx);
            } else {
                queue.release(idx);
            }
            continue;
        }

        match outcome {
            Ok(()) => {
                source_error_streak = 0;
                if now_completed >= piece_length {
                    pool.record_success(&mirror_key, downloaded, started.elapsed().as_secs_f64());
                    queue.complete(idx);
                    retry_count = 0;
                } else if now_completed > already {
                    pool.record_success(&mirror_key, downloaded, started.elapsed().as_secs_f64());
                    queue.release(idx);
                    retry_count = 0;
                } else {
                    queue.release(idx);
                    charge_retry_if_no_progress(&mut retry_count, downloaded);
                    if retry_count > max_retries {
                        return Err(format!(
                            "Worker {worker_id} failed after {max_retries} retries on \
                             piece {idx}: server closed stream early"
                        ));
                    }
                    tracing::warn!(
                        "Worker {worker_id} piece {idx} attempt \
                         {retry_count}/{max_retries}: early EOF, will retry"
                    );
                    if !cancellable_sleep(
                        &cancel_token,
                        std::time::Duration::from_secs(retry_count as u64),
                    )
                    .await
                    {
                        return Err("Download cancelled".to_string());
                    }
                }
            }
            Err(PieceDownloadError::Cancelled) => {
                queue.release(idx);
                return Err("Download cancelled".to_string());
            }
            Err(PieceDownloadError::Changed(error)) => {
                queue.release(idx);
                pool.changed.store(true, Ordering::Release);
                cancel_token.cancel();
                return Err(format!("Worker {worker_id}: {error}"));
            }
            Err(PieceDownloadError::Storage(error)) => {
                queue.release(idx);
                return Err(format!(
                    "Worker {worker_id} local storage failure on piece {idx}: {error}"
                ));
            }
            Err(PieceDownloadError::Source(error)) => {
                queue.release(idx);
                if used_resolved && matches!(http_error_status(&error), Some(401 | 403 | 404 | 410))
                {
                    tracing::debug!("Cached redirect target rejected ({error}); re-resolving");
                    pool.forget_resolved(mirror_idx);
                    continue;
                }
                source_error_streak = source_error_streak.saturating_add(1);
                if !charge_retry_if_no_progress(&mut retry_count, downloaded) {
                    pool.record_success(&mirror_key, downloaded, started.elapsed().as_secs_f64());
                    let backoff = partial_error_backoff(source_error_streak);
                    tracing::warn!(
                        "Worker {worker_id} piece {idx} on {mirror_key} failed after writing \
                         {downloaded} bytes: {error}; retry budget reset, retrying in {}ms",
                        backoff.as_millis()
                    );
                    if !cancellable_sleep(&cancel_token, backoff).await {
                        return Err("Download cancelled".to_string());
                    }
                    continue;
                }
                pool.record_failure(&mirror_key);
                if retry_count > max_retries {
                    return Err(format!(
                        "Worker {worker_id} failed after {max_retries} retries on \
                         piece {idx}: {error}"
                    ));
                }
                tracing::warn!(
                    "Worker {worker_id} piece {idx} on {mirror_key} attempt \
                     {retry_count}/{max_retries}: {error}, will retry"
                );
                let delay = pool.retry_delay(&error, retry_count);
                // A long back-off must not hold up a download the other workers finished
                tokio::select! {
                    _ = queue.wait_until_finished() => {}
                    slept = cancellable_sleep(&cancel_token, delay) => {
                        if !slept {
                            return Err("Download cancelled".to_string());
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
