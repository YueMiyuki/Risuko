use std::sync::atomic::AtomicUsize;

use super::*;

async fn with_failing_sync<T>(root: &Path, work: impl std::future::Future<Output = T>) -> T {
    FAIL_SYNC_UNDER.lock().push(root.to_path_buf());
    let result = work.await;
    FAIL_SYNC_UNDER.lock().retain(|dir| dir != root);
    result
}

#[tokio::test]
async fn a_write_that_lands_after_a_flush_is_flushed_next_time() {
    let dir = scratch();
    let storage = Arc::new(FilesystemStorage::new(&two_files(), &dir.root));
    let hold = storage.hold_next_write();
    let writer = tokio::spawn({
        let storage = storage.clone();
        async move { storage.write_at(0, &[7; 10]).await }
    });
    hold.reached.notified().await;
    storage.sync_written().await.unwrap();
    hold.release.notify_one();
    writer.await.unwrap().unwrap();
    assert!(is_dirty(&storage));
}

#[tokio::test]
async fn a_write_whose_file_was_closed_during_a_flush_is_queued_again() {
    let dir = scratch();
    let pool = Arc::new(HandlePool::new(8));
    let info = numbered_files(9, 1);
    let storage = Arc::new(FilesystemStorage::with_pool(&info, &dir.root, pool));
    let hold = storage.hold_next_write();
    let writer = tokio::spawn({
        let storage = storage.clone();
        async move { storage.write_at(0, &[1]).await }
    });
    hold.reached.notified().await;
    for i in 1..9 {
        storage.write_at(i, &[2]).await.unwrap();
    }
    storage.sync_written().await.unwrap();
    assert!(storage.owner.unsynced.lock().is_empty());
    hold.release.notify_one();
    writer.await.unwrap().unwrap();
    assert!(storage.owner.unsynced.lock().contains(&dir.root.join("f0")));
    assert!(is_dirty(&storage));
}

#[tokio::test]
async fn a_dropped_writer_still_leaves_its_write_to_be_flushed() {
    let dir = scratch();
    let storage = Arc::new(FilesystemStorage::new(&two_files(), &dir.root));
    storage.write_at(0, &[1; 30]).await.unwrap();
    storage.read_block_cached(0, 30, 0, 5).await.unwrap();
    storage.sync_written().await.unwrap();
    let mut writing = Box::pin(storage.write_at(0, &[2; 30]));
    // Polled until the blocking write has been handed over, then given up
    while !is_dirty(&storage) {
        assert!(futures_util::poll!(writing.as_mut()).is_pending());
        tokio::task::yield_now().await;
    }
    drop(writing);
    drop(storage.io_gate.write().await);
    assert!(is_dirty(&storage));
    let got = storage.read_block_cached(0, 30, 0, 5).await.unwrap();
    assert_eq!(got[..], [2; 5]);
}

#[tokio::test]
async fn a_failed_flush_disqualifies_those_files_for_good() {
    let dir = scratch();
    let storage = FilesystemStorage::new(&two_files(), &dir.root);
    storage.write_at(0, &[7; 16]).await.unwrap();
    storage.sync_written().await.unwrap();
    assert!(!storage.flush_has_failed());

    storage.write_at(0, &[8; 16]).await.unwrap();
    let failed = with_failing_sync(&dir.root, storage.sync_written()).await;
    assert!(failed.is_err());
    storage.sync_written().await.unwrap();
    storage.close_handles().await.unwrap();
    assert!(storage.flush_has_failed());
    assert!(FilesystemStorage::new(&two_files(), &dir.root).flush_has_failed());
    let elsewhere = scratch();
    assert!(!FilesystemStorage::new(&two_files(), &elsewhere.root).flush_has_failed());
}

#[tokio::test]
async fn closing_reports_a_failed_sync_once_and_files_reopen() {
    let dir = scratch();
    let storage = FilesystemStorage::new(&two_files(), &dir.root);
    storage.write_at(0, &[7; 16]).await.unwrap();
    let first = with_failing_sync(&dir.root, storage.close_handles()).await;
    assert!(first.is_err());
    storage.close_handles().await.unwrap();
    assert_eq!(storage.pool.files_of(storage.owner.id), [0usize; 0]);
    assert_eq!(storage.read_owned(0, 16).await.unwrap(), [7; 16]);
}

#[tokio::test]
async fn a_flush_shares_a_few_jobs_and_keeps_the_first_error() {
    use crate::storage::io_path::{in_blocking_jobs, SYNC_JOBS};
    let threads = Arc::new(Mutex::new(HashSet::new()));
    let ran = Arc::new(AtomicUsize::new(0));
    let (seen, count) = (threads.clone(), ran.clone());
    let result = in_blocking_jobs((0..200).collect(), SYNC_JOBS, move |item| {
        seen.lock().insert(std::thread::current().id());
        count.fetch_add(1, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(2));
        match item {
            3 => Err(io::Error::other("flush refused")),
            _ => Ok(()),
        }
    })
    .await;
    assert_eq!(result.unwrap_err().to_string(), "flush refused");
    assert_eq!(ran.load(Ordering::Relaxed), 200);
    assert!(threads.lock().len() <= SYNC_JOBS);
}
