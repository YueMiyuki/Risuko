use super::*;

#[test]
fn temporary_http_statuses_are_retried_on_a_single_connection() {
    for status in [
        "412 Precondition Failed",
        "429 Too Many Requests",
        "503 Service Unavailable",
    ] {
        assert!(is_transient_single_error(
            &format!("HTTP error: {status}"),
            true
        ));
    }
    for status in [
        "403 Forbidden",
        "404 Not Found",
        "416 Range Not Satisfiable",
    ] {
        assert!(!is_transient_single_error(
            &format!("HTTP error: {status}"),
            true
        ));
    }
    assert!(!is_transient_single_error(
        "HTTP error: 503 Service Unavailable",
        false
    ));
    assert!(is_transient_single_error(
        "HTTP error: 412 Precondition Failed",
        false
    ));
}

#[tokio::test]
async fn piece_writer_failures_are_classified_as_storage_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("read-only.bin");
    std::fs::write(&path, b"existing").unwrap();
    let file = Arc::new(std::fs::File::open(path).unwrap());
    let completed = Arc::new(AtomicU64::new(0));
    let piece_completed = Arc::new(AtomicU32::new(0));
    let writer = ChunkWriter::spawn(
        file,
        0,
        Some(1),
        Arc::clone(&completed),
        None,
        Some(Arc::clone(&piece_completed)),
    );
    let _ = writer.send(Bytes::from_static(b"x")).await;

    let error = finish_piece_writer(writer).await.unwrap_err();

    assert!(matches!(error, PieceDownloadError::Storage(_)));
    assert_eq!(completed.load(Ordering::Relaxed), 0);
    assert_eq!(piece_completed.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn chunk_writer_flushes_partial_buffer_after_flush_interval() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("partial.bin");
    let file = Arc::new(
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .read(true)
            .truncate(true)
            .open(&path)
            .unwrap(),
    );
    let completed = Arc::new(AtomicU64::new(0));
    let worker_completed = Arc::new(AtomicU64::new(0));
    let piece_completed = Arc::new(AtomicU32::new(0));
    let writer = ChunkWriter::spawn(
        file,
        0,
        None,
        Arc::clone(&completed),
        Some(Arc::clone(&worker_completed)),
        Some(Arc::clone(&piece_completed)),
    );

    assert!(writer.send(Bytes::from_static(b"small-chunk")).await);

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while completed.load(Ordering::Relaxed) < 11
        || worker_completed.load(Ordering::Relaxed) < 11
        || piece_completed.load(Ordering::Relaxed) < 11
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "ChunkWriter did not flush partial buffer within deadline"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    assert_eq!(completed.load(Ordering::Relaxed), 11);
    assert_eq!(worker_completed.load(Ordering::Relaxed), 11);
    assert_eq!(piece_completed.load(Ordering::Relaxed), 11);
    assert_eq!(std::fs::read(&path).unwrap(), b"small-chunk");

    assert_eq!(writer.finish().await.unwrap(), 11);
}

#[test]
fn a_stalled_disk_holds_at_most_four_mebibytes_of_chunks() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        for (chunk, fits) in [
            (400 * 1024, 10),
            (16 * 1024, CHUNK_CHANNEL_CAPACITY),
            (8 * 1024 * 1024, 1),
        ] {
            let (release, held) = std::sync::mpsc::channel::<()>();
            let blocker = tokio::task::spawn_blocking(move || held.recv());
            let dir = tempfile::tempdir().unwrap();
            let file = Arc::new(fs::File::create(dir.path().join("f")).unwrap());
            let writer = ChunkWriter::spawn(file, 0, None, Arc::new(AtomicU64::new(0)), None, None);
            let bytes = Bytes::from(vec![0u8; chunk]);
            let mut queued = 0;
            while tokio::time::timeout(
                std::time::Duration::from_millis(20),
                writer.send(bytes.clone()),
            )
            .await
            .is_ok()
            {
                queued += 1;
                assert!(queued <= 64);
            }
            assert_eq!(queued, fits, "{chunk} byte chunks");
            drop(release);
            let _ = blocker.await;
            assert_eq!(writer.finish().await.unwrap(), (chunk * fits) as u64);
        }
    });
}

#[tokio::test]
async fn idle_timeout_fires_and_cancel_wins() {
    let cancel = CancellationToken::new();
    let r = with_idle_timeout(
        Some(std::time::Duration::from_millis(20)),
        &cancel,
        std::future::pending::<()>(),
    )
    .await;
    assert_eq!(r, Err(IdleError::TimedOut));
    let r = with_idle_timeout(None, &cancel, async { 7 }).await;
    assert_eq!(r, Ok(7));
    cancel.cancel();
    let r = with_idle_timeout(None, &cancel, std::future::pending::<()>()).await;
    assert_eq!(r, Err(IdleError::Cancelled));
}

#[tokio::test]
async fn speed_tracker_publishes_the_rate_and_clears_it_on_cancel() {
    let completed = Arc::new(AtomicU64::new(0));
    let speed = Arc::new(AtomicU64::new(0));
    let cancel = CancellationToken::new();
    let handle = spawn_speed_tracker(completed.clone(), speed.clone(), cancel.clone());

    let mut seen = 0;
    for _ in 0..20 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        completed.fetch_add(25_000, Ordering::Relaxed);
        seen = speed.load(Ordering::Relaxed);
        if seen > 0 {
            break;
        }
    }
    assert!(seen > 0, "speed stayed at zero");

    cancel.cancel();
    handle.await.unwrap();
    assert_eq!(speed.load(Ordering::Relaxed), 0);
}
