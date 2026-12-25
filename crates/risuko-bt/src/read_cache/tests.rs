use super::*;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

fn cache(torrent_capacity: usize) -> ReadCache {
    ReadCache::new(torrent_capacity, TOTAL_CAPACITY)
}

// Returns whether the extent had to be loaded
async fn read(cache: &ReadCache, owner: u64, start: u64, len: usize) -> bool {
    let loads = AtomicUsize::new(0);
    let load = || async {
        loads.fetch_add(1, Ordering::Relaxed);
        Ok(vec![7; len])
    };
    assert_eq!(cache.get(owner, start, len, load).await.unwrap().len(), len);
    loads.load(Ordering::Relaxed) == 1
}

#[test]
fn extents_follow_piece_size() {
    assert_eq!(
        extent_for(1000, 262_144, 16_384, 16_384),
        Some((1000, 131_072))
    );
    assert_eq!(
        extent_for(1000, 262_144, 147_456, 16_384),
        Some((132_072, 131_072))
    );
    let big = 4 * 1024 * 1024;
    assert_eq!(
        extent_for(0, big, 300_000, 16_384),
        Some((262_144, 131_072))
    );
    assert_eq!(extent_for(0, big, 262_144 - 8_192, 16_384), None);
    assert_eq!(extent_for(0, 16_384, 0, 16_384), None);
    let odd = 1024 * 1024 + 100_000;
    assert_eq!(
        extent_for(0, odd, 1024 * 1024 + 10, 100),
        Some((1024 * 1024, 100_000))
    );
}

#[tokio::test]
async fn the_least_recently_used_extent_of_a_full_torrent_goes_first() {
    let cache = cache(64);
    assert!(read(&cache, 1, 0, 32).await);
    assert!(read(&cache, 1, 32, 32).await);
    assert!(!read(&cache, 1, 0, 32).await);
    assert!(read(&cache, 1, 64, 32).await);
    assert!(!read(&cache, 1, 0, 32).await);
    assert!(read(&cache, 1, 32, 32).await);
    assert_eq!(cache.inner.lock().bytes, 64);
}

#[tokio::test]
async fn a_full_cache_takes_the_oldest_extent_of_any_torrent() {
    let cache = ReadCache::new(64, 96);
    for start in [0, 32] {
        assert!(read(&cache, 1, start, 32).await);
    }
    assert!(read(&cache, 2, 0, 32).await);
    assert!(read(&cache, 2, 32, 32).await);
    assert_eq!(cache.inner.lock().bytes, 96);
    assert!(!read(&cache, 1, 32, 32).await);
    assert!(read(&cache, 1, 0, 32).await);
    cache.forget(1);
    cache.forget(2);
    assert_eq!(cache.inner.lock().bytes, 0);
    assert!(cache.inner.lock().held.is_empty());
}

#[tokio::test(start_paused = true)]
async fn idle_entries_are_trimmed() {
    let cache = cache(64);
    assert!(read(&cache, 1, 0, 32).await);
    tokio::time::advance(MAX_IDLE / 2).await;
    cache.trim_idle();
    assert_eq!(cache.inner.lock().bytes, 32);
    tokio::time::advance(MAX_IDLE).await;
    cache.trim_idle();
    assert_eq!(cache.inner.lock().bytes, 0);
}

#[tokio::test]
async fn only_an_overlapping_write_to_the_same_torrent_invalidates() {
    let cache = cache(1024);
    assert!(read(&cache, 1, 0, 64).await);
    cache.invalidate(1, 64, 10);
    cache.invalidate(2, 0, 64);
    assert!(!read(&cache, 1, 0, 64).await);
    cache.invalidate(1, 63, 10);
    assert!(read(&cache, 1, 0, 64).await);
}

#[tokio::test]
async fn a_waiting_reader_is_told_when_the_load_it_shares_goes_away() {
    let cache = Arc::new(cache(1024));
    let start = || {
        let cache = cache.clone();
        tokio::spawn(async move { cache.get(1, 0, 16, std::future::pending).await })
    };
    let first = start();
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    let second = start();
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    first.abort();
    assert!(second.await.unwrap().is_err());
    assert!(cache.inner.lock().inflight.is_empty());
}

#[tokio::test]
async fn a_load_that_an_invalidation_overtook_is_not_kept() {
    let cache = Arc::new(cache(1024));
    let (gate, gated) = oneshot::channel::<()>();
    let reading = tokio::spawn({
        let cache = cache.clone();
        async move {
            cache
                .get(1, 0, 16, || async move {
                    let _ = gated.await;
                    Ok(vec![0; 16])
                })
                .await
        }
    });
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    cache.invalidate(1, 0, 1);
    let _ = gate.send(());
    reading.await.unwrap().unwrap();
    assert_eq!(cache.inner.lock().bytes, 0);
}
