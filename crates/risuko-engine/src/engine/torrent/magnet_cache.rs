use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::FutureExt;
use tokio::sync::{watch, Mutex};
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
pub(super) struct ResolvedMagnetMeta {
    pub bytes: Arc<[u8]>,
    pub peers: Arc<[SocketAddr]>,
    pub tracker_peers: Arc<[SocketAddr]>,
}

struct CachedMagnetMeta {
    meta: Arc<ResolvedMagnetMeta>,
    expires_at: Instant,
}

type SharedMagnetResult = Result<Arc<ResolvedMagnetMeta>, Arc<str>>;

pub(crate) const MAGNET_ROUTE_CHANGED: &str =
    "P2P proxy profile changed; magnet resolution cancelled";

struct InFlightMagnet {
    generation: u64,
    sender: watch::Sender<Option<SharedMagnetResult>>,
}

struct MagnetMetaCacheState {
    completed: HashMap<[u8; 20], CachedMagnetMeta>,
    in_flight: HashMap<[u8; 20], InFlightMagnet>,
    generation: u64,
    cancellation: CancellationToken,
}

impl Default for MagnetMetaCacheState {
    fn default() -> Self {
        Self {
            completed: HashMap::new(),
            in_flight: HashMap::new(),
            generation: 0,
            cancellation: CancellationToken::new(),
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct MagnetMetaCache {
    state: Arc<Mutex<MagnetMetaCacheState>>,
}

// The dialog that shows the files of a magnet closes right before its download starts
const UNWATCHED_LOOKUP_LIMIT: Duration = Duration::from_secs(10);
const MAGNET_META_CACHE_TTL: Duration = Duration::from_secs(15 * 60);
const MAGNET_META_CACHE_MAX: usize = 16;

impl MagnetMetaCache {
    pub(super) async fn get_or_resolve<F, Fut>(
        &self,
        key: [u8; 20],
        resolver: F,
    ) -> Result<Arc<ResolvedMagnetMeta>, String>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<ResolvedMagnetMeta, String>> + Send + 'static,
    {
        let receiver = {
            let mut state = self.state.lock().await;
            let now = Instant::now();
            state.completed.retain(|_, entry| entry.expires_at > now);

            if let Some(entry) = state.completed.get(&key) {
                tracing::info!(
                    "Magnet metadata cache hit ({} peers)",
                    entry.meta.peers.len()
                );
                return Ok(entry.meta.clone());
            }

            if let Some(in_flight) = state.in_flight.get(&key) {
                tracing::info!("Joining in-flight magnet metadata resolution");
                in_flight.sender.subscribe()
            } else {
                let (sender, receiver) = watch::channel(None);
                let generation = state.generation;
                let cancellation = state.cancellation.clone();
                state.in_flight.insert(
                    key,
                    InFlightMagnet {
                        generation,
                        sender: sender.clone(),
                    },
                );

                let lookup = Lookup {
                    cache: self.clone(),
                    key,
                    generation,
                    sender,
                };
                tokio::spawn(lookup.run(resolver(), cancellation));

                receiver
            }
        };

        Self::await_result(receiver).await
    }

    pub(super) async fn route_snapshot(&self) -> (u64, CancellationToken) {
        let state = self.state.lock().await;
        (state.generation, state.cancellation.clone())
    }

    pub(super) async fn route_snapshot_for(
        &self,
        expected_generation: u64,
    ) -> Result<CancellationToken, String> {
        let state = self.state.lock().await;
        if state.generation != expected_generation {
            return Err(MAGNET_ROUTE_CHANGED.to_string());
        }
        Ok(state.cancellation.clone())
    }

    pub(super) async fn invalidate(&self) {
        let senders = {
            let mut state = self.state.lock().await;
            state.generation = state.generation.wrapping_add(1);
            state.completed.clear();
            state.cancellation.cancel();
            state.cancellation = CancellationToken::new();
            state
                .in_flight
                .drain()
                .map(|(_, entry)| entry.sender)
                .collect::<Vec<_>>()
        };

        for sender in senders {
            let _ = sender.send(Some(Err(Arc::<str>::from(MAGNET_ROUTE_CHANGED))));
        }
    }

    async fn await_result(
        mut receiver: watch::Receiver<Option<SharedMagnetResult>>,
    ) -> Result<Arc<ResolvedMagnetMeta>, String> {
        loop {
            if let Some(result) = receiver.borrow().clone() {
                return result.map_err(|error| error.to_string());
            }
            receiver
                .changed()
                .await
                .map_err(|_| "Magnet metadata resolver stopped unexpectedly".to_string())?;
        }
    }
}

impl MagnetMetaCacheState {
    fn remember(&mut self, key: [u8; 20], meta: Arc<ResolvedMagnetMeta>) {
        let expires_at = Instant::now() + MAGNET_META_CACHE_TTL;
        self.completed
            .insert(key, CachedMagnetMeta { meta, expires_at });
        while self.completed.len() > MAGNET_META_CACHE_MAX {
            let oldest = self.completed.iter().min_by_key(|(_, e)| e.expires_at);
            let Some(oldest) = oldest.map(|(key, _)| *key) else {
                break;
            };
            self.completed.remove(&oldest);
        }
    }

    fn forget_lookup(&mut self, key: [u8; 20], generation: u64) {
        let entry = self.in_flight.get(&key);
        if entry.is_some_and(|entry| entry.generation == generation) {
            self.in_flight.remove(&key);
        }
    }
}

struct Lookup {
    cache: MagnetMetaCache,
    key: [u8; 20],
    generation: u64,
    sender: watch::Sender<Option<SharedMagnetResult>>,
}

impl Lookup {
    async fn run<Fut>(self, resolve: Fut, cancellation: CancellationToken)
    where
        Fut: Future<Output = Result<ResolvedMagnetMeta, String>> + Send,
    {
        let result = tokio::select! {
            result = AssertUnwindSafe(resolve).catch_unwind() => match result {
                Ok(result) => result.map(Arc::new).map_err(Arc::<str>::from),
                Err(_) => {
                    tracing::warn!("Magnet metadata resolver panicked");
                    Err("Magnet metadata resolver panicked".into())
                }
            },
            _ = cancellation.cancelled() => Err(MAGNET_ROUTE_CHANGED.into()),
            () = self.given_up() => return,
        };

        let mut state = self.cache.state.lock().await;
        let result = if state.generation != self.generation {
            Err(MAGNET_ROUTE_CHANGED.into())
        } else {
            if let Ok(meta) = &result {
                state.remember(self.key, meta.clone());
            }
            state.forget_lookup(self.key, self.generation);
            result
        };
        drop(state);
        let _ = self.sender.send(Some(result));
    }

    async fn given_up(&self) {
        loop {
            self.sender.closed().await;
            tokio::time::sleep(UNWATCHED_LOOKUP_LIMIT).await;
            // New callers join under this lock
            let mut state = self.cache.state.lock().await;
            if self.sender.receiver_count() == 0 {
                state.forget_lookup(self.key, self.generation);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn resolved_meta(byte: u8) -> ResolvedMagnetMeta {
        ResolvedMagnetMeta {
            bytes: Arc::from(vec![byte].into_boxed_slice()),
            peers: Arc::from(Vec::<SocketAddr>::new().into_boxed_slice()),
            tracker_peers: Arc::from(Vec::<SocketAddr>::new().into_boxed_slice()),
        }
    }

    #[tokio::test]
    async fn magnet_cache_singleflights_concurrent_callers() {
        let cache = MagnetMetaCache::default();
        let key = [7; 20];
        let calls = Arc::new(AtomicUsize::new(0));

        let first_calls = calls.clone();
        let first = cache.get_or_resolve(key, move || async move {
            first_calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(25)).await;
            Ok(resolved_meta(42))
        });

        let second_calls = calls.clone();
        let second = cache.get_or_resolve(key, move || async move {
            second_calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(25)).await;
            Ok(resolved_meta(42))
        });

        let (first, second) = tokio::join!(first, second);
        assert_eq!(first.unwrap().bytes.as_ref(), &[42]);
        assert_eq!(second.unwrap().bytes.as_ref(), &[42]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let cached_calls = calls.clone();
        let cached = cache
            .get_or_resolve(key, move || async move {
                cached_calls.fetch_add(1, Ordering::SeqCst);
                Ok(resolved_meta(99))
            })
            .await
            .unwrap();
        assert_eq!(cached.bytes.as_ref(), &[42]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_magnet_lookup_ends_once_nobody_waits_for_it() {
        let cache = MagnetMetaCache::default();
        let key = [5; 20];
        for joined in [false, true] {
            let ended = CancellationToken::new();
            let running = ended.clone().drop_guard();
            let lookup = cache.get_or_resolve(key, move || async move {
                let _running = running;
                tokio::time::sleep(Duration::from_secs(50)).await;
                Ok(resolved_meta(1))
            });
            let given_up = tokio::time::timeout(Duration::from_secs(1), lookup).await;
            assert!(given_up.is_err());
            if joined {
                tokio::time::sleep(UNWATCHED_LOOKUP_LIMIT / 2).await;
                let again = cache.get_or_resolve(key, || async { Ok(resolved_meta(2)) });
                assert_eq!(again.await.unwrap().bytes.as_ref(), &[1]);
            } else {
                assert!(!ended.is_cancelled());
                tokio::time::sleep(UNWATCHED_LOOKUP_LIMIT * 2).await;
                assert!(ended.is_cancelled());
                assert!(cache.state.lock().await.in_flight.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn magnet_cache_failure_does_not_poison_retry() {
        let cache = MagnetMetaCache::default();
        let key = [9; 20];

        let error = cache
            .get_or_resolve(key, || async { Err("first attempt failed".to_string()) })
            .await
            .unwrap_err();
        assert_eq!(error, "first attempt failed");

        let retried = cache
            .get_or_resolve(key, || async { Ok(resolved_meta(11)) })
            .await
            .unwrap();
        assert_eq!(retried.bytes.as_ref(), &[11]);
    }

    #[tokio::test]
    async fn magnet_cache_is_bounded() {
        let cache = MagnetMetaCache::default();
        for i in 0..(MAGNET_META_CACHE_MAX as u8 + 4) {
            cache
                .get_or_resolve([i; 20], move || async move { Ok(resolved_meta(i)) })
                .await
                .unwrap();
        }
        assert_eq!(
            cache.state.lock().await.completed.len(),
            MAGNET_META_CACHE_MAX
        );
    }

    #[tokio::test]
    async fn magnet_cache_panic_does_not_leave_in_flight_entry() {
        let cache = MagnetMetaCache::default();
        let key = [4; 20];

        let error = tokio::time::timeout(Duration::from_secs(1), async {
            cache
                .get_or_resolve(key, || async {
                    panic!("resolver boom");
                    #[expect(unreachable_code, reason = "gives the future its output type")]
                    Ok(resolved_meta(0))
                })
                .await
        })
        .await
        .expect("panicked resolver should not hang")
        .unwrap_err();
        assert_eq!(error, "Magnet metadata resolver panicked");

        let retried = tokio::time::timeout(Duration::from_secs(1), async {
            cache
                .get_or_resolve(key, || async { Ok(resolved_meta(12)) })
                .await
        })
        .await
        .expect("retry after resolver panic should not hang")
        .unwrap();
        assert_eq!(retried.bytes.as_ref(), &[12]);
    }

    #[tokio::test]
    async fn magnet_cache_invalidation_cancels_old_route_and_clears_entries() {
        let cache = MagnetMetaCache::default();
        let key = [3; 20];
        let started = Arc::new(tokio::sync::Notify::new());
        let started_resolver = started.clone();
        let pending = tokio::spawn({
            let cache = cache.clone();
            async move {
                cache
                    .get_or_resolve(key, move || async move {
                        started_resolver.notify_one();
                        tokio::time::sleep(Duration::from_secs(60)).await;
                        Ok(resolved_meta(1))
                    })
                    .await
            }
        });

        tokio::time::timeout(Duration::from_secs(1), started.notified())
            .await
            .expect("metadata resolver did not start");
        cache.invalidate().await;
        let error = tokio::time::timeout(Duration::from_secs(1), pending)
            .await
            .expect("in-flight lookup was not cancelled")
            .expect("lookup task panicked")
            .expect_err("cancelled lookup unexpectedly succeeded");
        assert!(error.contains("P2P proxy profile changed"));

        let refreshed = cache
            .get_or_resolve(key, || async { Ok(resolved_meta(2)) })
            .await
            .unwrap();
        assert_eq!(refreshed.bytes.as_ref(), &[2]);
    }

    #[tokio::test]
    async fn delayed_resolver_cannot_adopt_the_new_route_generation() {
        let cache = MagnetMetaCache::default();
        let (old_generation, old_cancellation) = cache.route_snapshot().await;

        cache.invalidate().await;
        assert!(old_cancellation.is_cancelled());

        let error = cache
            .route_snapshot_for(old_generation)
            .await
            .expect_err("old resolver must not adopt the new route token");
        assert_eq!(error, MAGNET_ROUTE_CHANGED);

        let (new_generation, new_cancellation) = cache.route_snapshot().await;
        assert_ne!(new_generation, old_generation);
        assert!(!new_cancellation.is_cancelled());
    }
}
