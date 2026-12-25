use super::*;

#[test]
fn partial_error_progress_resets_retry_budget() {
    let mut retry_count = 3;

    assert!(!charge_retry_if_no_progress(&mut retry_count, 1));
    assert_eq!(retry_count, 0);
    assert!(charge_retry_if_no_progress(&mut retry_count, 0));
    assert_eq!(retry_count, 1);
}

#[test]
fn productive_source_errors_use_a_bounded_backoff() {
    assert_eq!(
        partial_error_backoff(1),
        std::time::Duration::from_millis(50)
    );
    assert_eq!(
        partial_error_backoff(3),
        std::time::Duration::from_millis(150)
    );
    assert_eq!(partial_error_backoff(u32::MAX), PARTIAL_ERROR_BACKOFF_MAX);
}

fn unreachable_worker(
    max_retries: u32,
) -> (
    Arc<MirrorPool>,
    Arc<PieceQueue>,
    tokio::task::JoinHandle<Result<(), String>>,
) {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let pool = Arc::new(MirrorPool::new(
        vec![format!("http://127.0.0.1:{port}/f")],
        super::super::uri_selector::Strategy::Feedback,
        1,
        None,
    ));
    let queue = Arc::new(PieceQueue::new(PIECE_SIZE));
    let (worker_pool, worker_queue) = (Arc::clone(&pool), Arc::clone(&queue));
    let worker = tokio::spawn(async move {
        piece_worker(
            0,
            &Client::builder().build().unwrap(),
            worker_pool,
            &[HeaderMap::new()],
            Arc::new(tempfile::tempfile().unwrap()),
            worker_queue,
            Arc::new(AtomicU64::new(0)),
            CancellationToken::new(),
            Throttle::unlimited(),
            None,
            None,
            None,
            None,
            max_retries,
            None,
        )
        .await
    });
    (pool, queue, worker)
}

#[tokio::test]
async fn an_unanswered_piece_request_waits_longer_each_time() {
    let started = std::time::Instant::now();
    let (_, _, worker) = unreachable_worker(1);

    let result = worker.await.unwrap();

    assert!(result.unwrap_err().contains("HTTP request failed"));
    assert!(started.elapsed() >= std::time::Duration::from_millis(1900));
}

#[tokio::test]
async fn a_worker_backing_off_leaves_once_the_download_is_finished() {
    let (pool, queue, worker) = unreachable_worker(5);
    let failed = || {
        let stats = pool.stats.lock();
        stats.get(&pool.keys[0]).is_some_and(|s| s.fail_count > 0)
    };
    while !failed() {
        assert!(!worker.is_finished());
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    queue.complete(0);

    let left = tokio::time::timeout(std::time::Duration::from_secs(1), worker).await;
    assert_eq!(left.expect("still backing off").unwrap(), Ok(()));
}

#[tokio::test]
async fn idle_worker_wakes_when_the_last_piece_completes() {
    let q = Arc::new(PieceQueue::new(PIECE_SIZE));
    let idx = q.claim_next().unwrap();
    let waiter = tokio::spawn({
        let q = Arc::clone(&q);
        async move { q.wait_for_change().await }
    });
    tokio::task::yield_now().await;
    q.complete(idx);
    tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
        .await
        .expect("completion wakes the idle worker")
        .unwrap();
    q.wait_for_change().await;
}
