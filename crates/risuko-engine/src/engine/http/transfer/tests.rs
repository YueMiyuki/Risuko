use super::*;
use futures_util::stream;

fn sink(file: File, capacity: usize) -> (Sink, Arc<AtomicU64>) {
    let completed = Arc::new(AtomicU64::new(0));
    let counters = Counters {
        completed: completed.clone(),
        piece: None,
    };
    (
        Sink::new(Arc::new(file), 0, capacity, None, counters),
        completed,
    )
}

#[tokio::test]
async fn a_failed_write_is_a_storage_error_and_counts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("read-only.bin");
    std::fs::write(&path, b"existing").unwrap();
    let (sink, completed) = sink(File::open(path).unwrap(), 1024);
    let flow = Flow {
        cancel: &CancellationToken::new(),
        throttle: &Throttle::unlimited(),
        idle: None,
    };
    let body = stream::iter([Ok::<_, String>(Bytes::from_static(b"x"))]);

    let broken = transfer(body, sink, None, flow).await.unwrap_err();

    assert!(matches!(broken, Broken::Storage(_)), "{broken:?}");
    assert_eq!(completed.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn bytes_of_a_quiet_connection_reach_the_file_before_it_ends() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("partial.bin");
    let (sink, completed) = sink(File::create(&path).unwrap(), 256 << 10);
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let throttle = Throttle::unlimited();
    let flow = Flow {
        cancel: &cancel,
        throttle: &throttle,
        idle: None,
    };
    let body = stream::iter([Ok::<_, String>(Bytes::from_static(b"small-chunk"))])
        .chain(stream::pending());
    let watch = async {
        let deadline = Instant::now() + Duration::from_secs(5);
        while completed.load(Ordering::Relaxed) < 11 {
            assert!(Instant::now() < deadline, "the buffer was never flushed");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        stop.cancel();
    };

    let (ended, ()) = tokio::join!(transfer(body, sink, None, flow), watch);

    assert_eq!(ended, Err(Broken::Cancelled));
    assert_eq!(std::fs::read(&path).unwrap(), b"small-chunk");
}

#[tokio::test]
async fn chunks_of_any_size_land_in_order_and_stop_at_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.bin");
    let (sink, completed) = sink(File::create(&path).unwrap(), 16);
    let data: Vec<u8> = (0..100).collect();
    let chunks = [&data[..3], &data[3..40], &data[40..41], &data[41..]]
        .map(|chunk| Ok::<_, String>(Bytes::copy_from_slice(chunk)));
    let flow = Flow {
        cancel: &CancellationToken::new(),
        throttle: &Throttle::unlimited(),
        idle: None,
    };

    let end = transfer(stream::iter(chunks), sink, Some(90), flow).await;

    assert_eq!(end, Ok(90));
    assert_eq!(completed.load(Ordering::Relaxed), 90);
    assert_eq!(std::fs::read(&path).unwrap(), data[..90]);
}

#[tokio::test]
async fn idle_timeout_fires_and_cancel_wins() {
    let cancel = CancellationToken::new();
    let timed_out = within(
        Some(Duration::from_millis(20)),
        &cancel,
        std::future::pending::<()>(),
    )
    .await;
    assert_eq!(timed_out, Err(Interrupted::TimedOut));
    assert_eq!(within(None, &cancel, async { 7 }).await, Ok(7));
    cancel.cancel();
    let cancelled = within(None, &cancel, std::future::pending::<()>()).await;
    assert_eq!(cancelled, Err(Interrupted::Cancelled));
}
