use super::*;
use crate::{
    util::{Reporter, PROGRESS_EMIT_INTERVAL},
    ShareEvent, ShareManager,
};
use iroh_blobs::{provider::events::RequestUpdate, Hash};
use provider::{follow_request, Sent};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

#[tokio::test]
async fn sender_progress_counts_every_file_of_a_request() {
    use iroh_blobs::provider::{
        events::{TransferCompleted, TransferProgress, TransferStarted},
        TransferStats,
    };

    let (updates, rx) = irpc::channel::mpsc::channel::<RequestUpdate>(1);
    let (events, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let sent = Arc::new(Mutex::new(Sent {
        total: 200,
        ..Sent::default()
    }));
    tokio::spawn(follow_request(rx, 2, Reporter::new("t", events), sent));

    let started = |index, size| -> RequestUpdate {
        let hash = Hash::EMPTY;
        TransferStarted { index, hash, size }.into()
    };
    let at = |end_offset| -> RequestUpdate { TransferProgress { end_offset }.into() };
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
        (at(96), 0),
        (started(1, 50), 0),
        (at(50), 0),
        (started(2, 100), 0),
        (at(100), 100),
        (started(3, 100), 100),
        (at(60), 160),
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

fn manager(data: &Path) -> Arc<ShareManager> {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    Arc::new(ShareManager::new(data.to_path_buf(), tx))
}

fn blobs_dir(manager: &ShareManager, id: &str) -> PathBuf {
    match lock(&manager.transfers).get(id) {
        Some(Transfer::Sending(sending)) => sending.blobs_dir.clone(),
        _ => panic!("{id} is not being sent"),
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
    let manager = manager(&data);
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
    assert!(lock(&manager.transfers).is_empty());
}

#[tokio::test]
async fn sending_again_under_an_id_replaces_the_earlier_share() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let file = dir.path().join("payload.txt");
    std::fs::write(&file, b"hello").unwrap();
    let manager = manager(&data);

    let id = "reused".to_string();
    manager
        .start_send(id.clone(), vec![file.clone()])
        .await
        .unwrap();
    let first = blobs_dir(&manager, &id);
    manager.start_send(id.clone(), vec![file]).await.unwrap();
    let second = blobs_dir(&manager, &id);

    assert_ne!(first, second);
    crate::test_support::wait_until_gone(&first).await;
    assert!(second.is_dir());
    manager.cancel(&id).await;
    assert!(!second.exists());
}

#[tokio::test]
async fn a_newer_send_wins_over_one_that_is_still_preparing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("payload.txt");
    std::fs::write(&file, b"hello").unwrap();
    let manager = manager(&dir.path().join("data"));

    let stalled = || {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let (manager, file) = (manager.clone(), file.clone());
        let send = tokio::spawn(async move {
            manager
                .start_send_with("same".to_string(), vec![file], move || async move {
                    let _ = entered_tx.send(());
                    let _ = release_rx.await;
                    bind_endpoint().await
                })
                .await
        });
        (send, entered_rx, release_tx)
    };
    let (first, entered, release_first) = stalled();
    entered.await.unwrap();
    let (second, entered, _release_second) = stalled();
    entered.await.unwrap();

    release_first.send(()).unwrap();
    let err = first.await.unwrap().unwrap_err();
    assert_eq!(err.to_string(), SEND_CANCELLED);
    assert!(lock(&manager.transfers).contains_key("same"));

    // A send whose caller gave up leaves nothing behind either
    second.abort();
    let _ = second.await;
    assert!(lock(&manager.transfers).is_empty());
}

#[tokio::test]
async fn start_send_closes_the_endpoint_when_the_store_cannot_be_opened() {
    let dir = tempfile::tempdir().unwrap();
    let blocked_data = dir.path().join("not-a-dir");
    std::fs::write(&blocked_data, b"file").unwrap();
    let file = dir.path().join("payload.txt");
    std::fs::write(&file, b"hello").unwrap();
    let manager = manager(&blocked_data);
    let is_bound = Arc::new(AtomicBool::new(false));
    let (bound_tx, mut bound_rx) = tokio::sync::oneshot::channel::<Endpoint>();

    let flag = is_bound.clone();
    let err = manager
        .start_send_with("bad-store".to_string(), vec![file], move || async move {
            let endpoint = bind_endpoint().await?;
            flag.store(true, Ordering::SeqCst);
            let _ = bound_tx.send(endpoint.clone());
            Ok(endpoint)
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("failed to open blob store"));
    assert!(is_bound.load(Ordering::SeqCst));
    assert!(bound_rx.try_recv().unwrap().is_closed());
    assert!(lock(&manager.transfers).is_empty());
}

#[tokio::test]
async fn a_failed_endpoint_leaves_no_blob_store() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let file = dir.path().join("payload.txt");
    std::fs::write(&file, b"hello").unwrap();
    let manager = manager(&data);

    let err = manager
        .start_send_with("bad-ep".to_string(), vec![file], || async {
            anyhow::bail!("synthetic bind failure")
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("synthetic bind failure"));
    assert_eq!(std::fs::read_dir(&data).unwrap().count(), 0);
    assert!(lock(&manager.transfers).is_empty());
}
