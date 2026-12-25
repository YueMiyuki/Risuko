use super::*;
use crate::types::SlskTarget;
use tokio::time::sleep;

fn job(dir: &Path, size: Option<u64>, keep_existing: bool) -> DownloadJob {
    DownloadJob {
        target: SlskTarget {
            username: "bob".into(),
            path: "song.mp3".into(),
            size,
        },
        part_path: dir.join("song.part"),
        final_path: dir.join("song.mp3"),
        keep_existing,
        total: Arc::default(),
        completed: Arc::default(),
        phase: Arc::default(),
        throttle: None,
        cancel: CancellationToken::new(),
    }
}

#[tokio::test]
async fn cancelling_interrupts_a_throttled_download_and_keeps_the_partial_file() {
    let dir = tempfile::tempdir().unwrap();
    let limiter = Arc::new(risuko_util::limiter::RateLimiter::new(1));
    let mut job = job(dir.path(), None, true);
    job.throttle = Some(Arc::new(Throttle::new(
        limiter,
        Arc::new(risuko_util::limiter::RateLimiter::unlimited()),
    )));
    let (near, mut far) = tokio::io::duplex(4 * CHUNK);
    far.write_all(&vec![7; 2 * CHUNK]).await.unwrap();
    let cancel = job.cancel.clone();
    tokio::spawn(async move {
        sleep(Duration::from_millis(100)).await;
        cancel.cancel();
    });
    let closed = CancellationToken::new();
    let received = timeout(
        Duration::from_secs(5),
        receive_file(&job, BoxedIo::new(near), 2 * CHUNK as u64, &closed, None),
    )
    .await
    .expect("cancel was not observed");
    assert!(
        matches!(received, Err(SlskError::Cancelled)),
        "{received:?}"
    );
    assert!(matches!(finish(&job).await, Err(SlskError::Cancelled)));
    assert!(job.part_path.exists() && !job.final_path.exists());
}

#[tokio::test]
async fn changed_remote_size_restarts_instead_of_corrupting_partial() {
    let dir = tempfile::tempdir().unwrap();
    let job = job(dir.path(), Some(10), false);
    std::fs::write(&job.part_path, b"OLD!").unwrap();
    let (near, mut far) = tokio::io::duplex(1024);
    let peer = tokio::spawn(async move {
        let mut offset = [0u8; 8];
        far.read_exact(&mut offset).await.unwrap();
        assert_eq!(u64::from_le_bytes(offset), 0);
        far.write_all(b"NEWDATA!").await.unwrap();
    });
    let closed = CancellationToken::new();
    receive_file(&job, BoxedIo::new(near), 8, &closed, None)
        .await
        .unwrap();
    peer.await.unwrap();
    assert_eq!(std::fs::read(&job.part_path).unwrap(), b"NEWDATA!");
}

#[test]
fn finished_downloads_never_replace_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let wanted = dir.path().join("song.mp3");
    std::fs::write(&wanted, b"mine").unwrap();
    let mut saved = Vec::new();
    for body in ["one", "two"] {
        let part = dir.path().join(format!("{body}.part"));
        std::fs::write(&part, body).unwrap();
        saved.push(commit(&part, &wanted, true).unwrap());
    }
    assert_eq!(std::fs::read(&wanted).unwrap(), b"mine");
    assert_eq!(
        saved,
        [
            dir.path().join("song (1).mp3"),
            dir.path().join("song (2).mp3")
        ]
    );
    assert_eq!(std::fs::read(&saved[1]).unwrap(), b"two");
}
