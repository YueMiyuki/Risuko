use super::*;
use crate::{
    node::{bind_endpoint, shutdown_store},
    util::{CancelSignal, PROGRESS_EMIT_INTERVAL},
    ShareEvent, ShareManager,
};
use iroh::Endpoint;
use iroh_blobs::{provider::events::RequestUpdate, store::fs::FsStore, Hash};
use std::{
    sync::{atomic::AtomicBool, Arc, Mutex},
    time::{Duration, Instant},
};

#[tokio::test]
async fn sender_progress_counts_every_file_of_a_request() {
    use iroh_blobs::provider::{
        events::{TransferCompleted, TransferProgress, TransferStarted},
        TransferStats,
    };

    let (updates, rx) = irpc::channel::mpsc::channel::<RequestUpdate>(1);
    let (events, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let tracker = Arc::new(Mutex::new(SendProgressTracker {
        total: 200,
        finished: 0,
        current_end: 0,
        last_emit: Instant::now(),
    }));
    watch_send_request(
        rx,
        2,
        "t".to_string(),
        events,
        Arc::new(AtomicBool::new(false)),
        tracker,
    );

    let started = |index, size| -> RequestUpdate {
        let hash = Hash::EMPTY;
        TransferStarted { index, hash, size }.into()
    };
    let sent = |end_offset| -> RequestUpdate { TransferProgress { end_offset }.into() };
    let completed: RequestUpdate = TransferCompleted {
        stats: Box::new(TransferStats {
            payload_bytes_sent: 96 + 50 + 200,
            other_bytes_sent: 0,
            other_bytes_read: 0,
            duration: Duration::ZERO,
        }),
    }
    .into();
    let steps = [
        (started(0, 96), 0),
        (sent(96), 0),
        (started(1, 50), 0),
        (sent(50), 0),
        (started(2, 100), 0),
        (sent(100), 100),
        (started(3, 100), 100),
        (sent(60), 160),
        (completed, 200),
    ];
    for (step, (update, expected)) in steps.into_iter().enumerate() {
        tokio::time::sleep(PROGRESS_EMIT_INTERVAL).await;
        updates.send(update).await.unwrap();
        let envelope = tokio::time::timeout(Duration::from_secs(5), seen.recv())
            .await
            .expect("no progress event")
            .unwrap();
        let ShareEvent::Progress { transferred, .. } = envelope.event else {
            panic!("{envelope:?}");
        };
        assert_eq!(transferred, expected, "step {step}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cancelling_a_preparing_send_stops_the_import() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let big = dir.path().join("big.bin");
    // sparse, and far too large to hash within the time limit
    std::fs::File::create(&big)
        .unwrap()
        .set_len(64 << 30)
        .unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let manager = Arc::new(ShareManager::new(data.clone(), tx));
    let send = tokio::spawn({
        let manager = manager.clone();
        async move { manager.start_send("prep".to_string(), vec![big]).await }
    });

    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!send.is_finished());
    manager.cancel("prep").await;

    let err = tokio::time::timeout(Duration::from_secs(4), send)
        .await
        .expect("send kept preparing")
        .unwrap()
        .unwrap_err();
    assert_eq!(err.to_string(), "Share cancelled");
    assert_eq!(std::fs::read_dir(&data).unwrap().count(), 0);
    assert!(manager.active.lock().unwrap().is_empty());
    assert!(manager.preparing.lock().unwrap().is_empty());
}

#[tokio::test]
async fn start_send_reusing_id_isolates_store_dirs_and_teardown() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let file = dir.path().join("payload.txt");
    std::fs::write(&file, b"hello").unwrap();

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mgr = ShareManager::new(data.clone(), tx);

    let _ = mgr
        .start_send("reused".to_string(), vec![file.clone()])
        .await
        .unwrap();
    let first_dir = mgr
        .active
        .lock()
        .unwrap()
        .get("reused")
        .unwrap()
        .blobs_dir
        .clone();
    let first_gen = mgr.active.lock().unwrap().get("reused").unwrap().generation;
    assert!(first_dir.is_dir());

    let old_transfer = mgr.active.lock().unwrap().remove("reused").unwrap();

    let _ = mgr
        .start_send("reused".to_string(), vec![file])
        .await
        .unwrap();
    let second_dir = mgr
        .active
        .lock()
        .unwrap()
        .get("reused")
        .unwrap()
        .blobs_dir
        .clone();
    let second_gen = mgr.active.lock().unwrap().get("reused").unwrap().generation;
    assert_ne!(first_dir, second_dir);
    assert_ne!(first_gen, second_gen);
    assert!(second_dir.is_dir());

    old_transfer.shutdown().await;
    assert!(!first_dir.exists());
    assert!(second_dir.is_dir());
    assert!(mgr.active.lock().unwrap().contains_key("reused"));

    mgr.cancel("reused").await;
    assert!(!second_dir.exists());
}

#[tokio::test]
async fn start_send_preparing_tracks_generations_and_cleans_up_on_drop() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let file = dir.path().join("payload.txt");
    std::fs::write(&file, b"hello").unwrap();

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let manager = Arc::new(ShareManager::new(data, tx));

    let (entered1_tx, entered1_rx) = tokio::sync::oneshot::channel::<()>();
    let (release1_tx, release1_rx) = tokio::sync::oneshot::channel::<()>();
    let send1 = tokio::spawn({
        let manager = manager.clone();
        let file = file.clone();
        async move {
            manager
                .start_send_with("same".to_string(), vec![file], move || async move {
                    let _ = entered1_tx.send(());
                    let _ = release1_rx.await;
                    bind_endpoint().await
                })
                .await
        }
    });
    entered1_rx.await.unwrap();

    let (gen1, cancel1) = manager
        .preparing
        .lock()
        .unwrap()
        .get("same")
        .cloned()
        .unwrap();
    assert!(!cancel1.is_cancelled());

    let (entered2_tx, entered2_rx) = tokio::sync::oneshot::channel::<()>();
    let (_release2_tx, release2_rx) = tokio::sync::oneshot::channel::<()>();
    let send2 = tokio::spawn({
        let manager = manager.clone();
        let file = file.clone();
        async move {
            manager
                .start_send_with("same".to_string(), vec![file], move || async move {
                    let _ = entered2_tx.send(());
                    if release2_rx.await.is_err() {
                        anyhow::bail!("aborted");
                    }
                    bind_endpoint().await
                })
                .await
        }
    });
    entered2_rx.await.unwrap();

    assert!(cancel1.is_cancelled());
    let (gen2, cancel2) = manager
        .preparing
        .lock()
        .unwrap()
        .get("same")
        .cloned()
        .unwrap();
    assert_ne!(gen1, gen2);
    assert!(!cancel2.is_cancelled());

    let _ = release1_tx.send(());
    let err1 = send1.await.unwrap().unwrap_err();
    assert_eq!(err1.to_string(), SEND_CANCELLED);

    let current_gen = manager
        .preparing
        .lock()
        .unwrap()
        .get("same")
        .map(|(g, _)| *g);
    assert_eq!(current_gen, Some(gen2));

    send2.abort();
    let _ = send2.await;
    assert!(cancel2.is_cancelled());
    assert!(manager.preparing.lock().unwrap().is_empty());
}

#[tokio::test]
async fn start_send_closes_endpoint_when_store_load_fails() {
    let dir = tempfile::tempdir().unwrap();
    let blocked_data = dir.path().join("not-a-dir");
    std::fs::write(&blocked_data, b"file").unwrap();
    let file = dir.path().join("payload.txt");
    std::fs::write(&file, b"hello").unwrap();

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let manager = ShareManager::new(blocked_data, tx);
    let (bound_tx, bound_rx) = tokio::sync::oneshot::channel::<Endpoint>();

    let err = manager
        .start_send_with("bad-store".to_string(), vec![file], move || async move {
            let endpoint = bind_endpoint().await?;
            let _ = bound_tx.send(endpoint.clone());
            Ok(endpoint)
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("failed to open blob store"));

    let endpoint = bound_rx.await.unwrap();
    assert!(endpoint.is_closed());
    assert!(manager.preparing.lock().unwrap().is_empty());
}

#[tokio::test]
async fn start_send_shuts_down_store_when_endpoint_task_fails() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let file = dir.path().join("payload.txt");
    std::fs::write(&file, b"hello").unwrap();

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let manager = ShareManager::new(data.clone(), tx);

    let (generation, blobs_dir) = unique_send_blobs_dir(&data, "bad-ep");
    let cancel = Arc::new(CancelSignal::new());
    let err = manager
        .start_send_inner(
            "bad-ep".to_string(),
            vec![file.clone()],
            generation,
            blobs_dir.clone(),
            cancel,
            || async { anyhow::bail!("synthetic bind failure") },
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("synthetic bind failure"));

    let reopened = FsStore::load(&blobs_dir).await.unwrap();
    shutdown_store(reopened.into()).await;
    std::fs::remove_dir_all(&blobs_dir).unwrap();

    let err = manager
        .start_send_with("bad-ep-2".to_string(), vec![file], || async {
            anyhow::bail!("synthetic bind failure")
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("synthetic bind failure"));
    assert_eq!(std::fs::read_dir(&data).unwrap().count(), 0);
    assert!(manager.preparing.lock().unwrap().is_empty());
    assert!(manager.active.lock().unwrap().is_empty());
}
