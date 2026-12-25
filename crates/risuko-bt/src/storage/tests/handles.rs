use super::*;

fn pooled(pool: &Arc<HandlePool>, root: &Path, files: usize) -> FilesystemStorage {
    FilesystemStorage::with_pool(&numbered_files(files, 1), root, pool.clone())
}

fn open_in(storage: &FilesystemStorage) -> Vec<usize> {
    storage.pool.files_of(storage.owner.id)
}

#[test]
fn the_budget_is_a_quarter_of_the_soft_limit_within_bounds() {
    for (soft, budget) in [
        (Some(100), 64),
        (Some(1_024), 256),
        (Some(1_048_576), 4_096),
        (None, 8_192),
    ] {
        assert_eq!(handle_budget_for(soft), budget, "{soft:?}");
    }
}

#[tokio::test]
async fn the_least_recently_used_file_of_any_torrent_is_closed_first() {
    let pool = Arc::new(HandlePool::new(8));
    let (a, b) = (scratch(), scratch());
    let idle = pooled(&pool, &a.root, 6);
    for i in 0..6 {
        idle.write_at(i, &[0xa0 + i as u8]).await.unwrap();
    }
    idle.read_owned(0, 1).await.unwrap();
    let busy = pooled(&pool, &b.root, 6);
    for i in 0..6 {
        busy.write_at(i, &[1]).await.unwrap();
        assert!(pool.len() <= 8);
    }
    assert_eq!(open_in(&idle), [0, 5]);
    assert_eq!(open_in(&busy).len(), 6);
    assert_eq!(idle.read_owned(1, 1).await.unwrap(), [0xa1]);

    drop(busy);
    assert_eq!(pool.len(), open_in(&idle).len());
    idle.close_handles().await.unwrap();
    assert_eq!(pool.len(), 0);
}

#[tokio::test]
async fn a_written_file_that_another_torrent_pushed_out_is_still_flushed() {
    let pool = Arc::new(HandlePool::new(8));
    let (a, b) = (scratch(), scratch());
    let first = pooled(&pool, &a.root, 1);
    first.write_at(0, &[5]).await.unwrap();
    let second = pooled(&pool, &b.root, 10);
    for i in 0..10 {
        second.write_at(i, &[6]).await.unwrap();
    }
    assert!(open_in(&first).is_empty());
    assert!(first.owner.unsynced.lock().contains(&a.root.join("f0")));
    assert!(is_dirty(&first));
    first.sync_written().await.unwrap();
    assert!(!is_dirty(&first) && first.owner.unsynced.lock().is_empty());
}

#[test]
fn concurrent_work_across_torrents_under_a_tiny_budget_finishes() {
    const FILES: usize = 6;
    let value = |s: usize, f: usize| (s * 16 + f + 1) as u8;
    let dirs: Vec<Scratch> = (0..4).map(|_| scratch()).collect();
    let roots: Vec<PathBuf> = dirs.iter().map(|d| d.root.clone()).collect();
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let pool = Arc::new(HandlePool::new(0));
            let storages: Vec<_> = roots.iter().map(|r| pooled(&pool, r, FILES)).collect();
            let storages = Arc::new(storages);
            for (s, storage) in storages.iter().enumerate() {
                for f in 0..FILES {
                    storage.write_at(f as u64, &[value(s, f)]).await.unwrap();
                }
            }
            let workers: Vec<_> = (0..8usize)
                .map(|worker| {
                    let storages = storages.clone();
                    tokio::spawn(async move {
                        for op in 0..50 {
                            let s = (worker + op) % storages.len();
                            let f = (worker * 5 + op * 7) % FILES;
                            let storage = &storages[s];
                            match (worker + op) % 5 {
                                0 => storage.sync_written().await.unwrap(),
                                1 | 2 => storage.write_at(f as u64, &[value(s, f)]).await.unwrap(),
                                _ => {
                                    let got = storage.read_owned(f as u64, 1).await.unwrap();
                                    assert_eq!(got, [value(s, f)], "torrent {s}, file {f}");
                                }
                            }
                        }
                    })
                })
                .collect();
            for worker in workers {
                worker.await.unwrap();
            }
            assert!(pool.len() <= 8);
            for storage in storages.iter() {
                storage.close_handles().await.unwrap();
                assert!(!is_dirty(storage));
            }
            assert_eq!(pool.len(), 0);
        });
        let _ = done.send(());
    });
    finished
        .recv_timeout(Duration::from_secs(60))
        .expect("the workload hung or panicked");
}
