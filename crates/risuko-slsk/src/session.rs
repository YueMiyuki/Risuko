use std::collections::HashMap;
use std::future::Future;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use risuko_http::{BoxedIo, ProxyConnector};
use tokio::sync::{mpsc, Notify, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::browse::Browse;
use crate::distributed::Distributed;
use crate::download::Downloads;
use crate::error::SlskError;
use crate::links::Peers;
use crate::server::PeerAddr;
use crate::shares::SharedIndex;
use crate::types::{RemoteDir, SearchResponse};
use crate::upload::Uploads;
use crate::waiters::{lock, Waiters};
use crate::wire::Writer;

const SIGNED_IN_ELSEWHERE: &str = "signed in from another location";
const MAX_SLOTS: usize = 64;

#[derive(Clone)]
pub struct SessionConfig {
    pub username: String,
    pub password: String,
    pub server: String,
    pub listen_port: Option<u16>,
    pub proxy: ProxyConnector,
    pub shares: Arc<SharedIndex>,
    pub upload_slots: usize,
    pub max_queued_per_user: usize,
    pub upload_throttle: Option<Arc<risuko_util::limiter::Throttle>>,
    pub browse_timeout: Duration,
}

impl std::fmt::Debug for SessionConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionConfig")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("server", &self.server)
            .field("listen_port", &self.listen_port)
            .finish_non_exhaustive()
    }
}

// Lock order: `peers` may be held while locking `browses`, `downloads` or `uploads`, never the reverse
pub(crate) struct Inner {
    pub cfg: SessionConfig,
    server_tx: mpsc::UnboundedSender<Vec<u8>>,
    pub public_ip: Option<IpAddr>,
    pub closed: CancellationToken,
    close_reason: OnceLock<String>,
    next_token: AtomicU32,
    next_id: AtomicU64,

    pub peers: Mutex<Peers>,
    pub dialling: Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
    pub listening_port: OnceLock<u16>,
    pub listen_error: OnceLock<String>,
    pub pierces: Waiters<u32, (BoxedIo, Option<IpAddr>)>,
    pub addresses: Waiters<(String, u64), PeerAddr>,
    pub folders: Waiters<(String, u32), Vec<RemoteDir>>,
    pub upload_replies: Waiters<u32, Result<(), String>>,
    pub searches: Mutex<HashMap<u32, mpsc::Sender<SearchResponse>>>,
    pub browses: Mutex<HashMap<String, Browse>>,
    pub downloads: Mutex<Downloads>,
    pub uploads: Mutex<Uploads>,

    pub distributed: Distributed,
    pub sharing: AtomicBool,
    pub slots: AtomicUsize,
    pub queue_limit: AtomicUsize,
    pub wake_uploads: Notify,
    pub average_upload_speed: AtomicU32,

    pub inbound: Semaphore,
    pub connect_backs: Arc<Semaphore>,
    pub search_replies: Arc<Semaphore>,
    pub share_replies: Arc<Semaphore>,
    pub parse_permits: Arc<Semaphore>,
}

impl Inner {
    pub fn new(
        cfg: SessionConfig,
        server_tx: mpsc::UnboundedSender<Vec<u8>>,
        public_ip: Option<IpAddr>,
    ) -> Arc<Self> {
        Arc::new(Self {
            slots: AtomicUsize::new(cfg.upload_slots.clamp(1, MAX_SLOTS)),
            queue_limit: AtomicUsize::new(cfg.max_queued_per_user),
            sharing: AtomicBool::new(!cfg.shares.is_empty()),
            cfg,
            server_tx,
            public_ip,
            closed: CancellationToken::new(),
            close_reason: OnceLock::new(),
            next_token: AtomicU32::new(rand::random::<u32>() >> 2),
            next_id: AtomicU64::new(1),
            peers: Mutex::default(),
            dialling: Mutex::default(),
            listening_port: OnceLock::new(),
            listen_error: OnceLock::new(),
            pierces: Waiters::default(),
            addresses: Waiters::default(),
            folders: Waiters::default(),
            upload_replies: Waiters::default(),
            searches: Mutex::default(),
            browses: Mutex::default(),
            downloads: Mutex::default(),
            uploads: Mutex::default(),
            distributed: Distributed::default(),
            wake_uploads: Notify::new(),
            average_upload_speed: AtomicU32::new(0),
            inbound: Semaphore::new(128),
            connect_backs: Arc::new(Semaphore::new(64)),
            search_replies: Arc::new(Semaphore::new(16)),
            share_replies: Arc::new(Semaphore::new(8)),
            parse_permits: Arc::new(Semaphore::new(4)),
        })
    }

    pub fn new_token(&self) -> u32 {
        let step = 1 + (rand::random::<u32>() & 0xff);
        self.next_token.fetch_add(step, Ordering::Relaxed).max(1)
    }

    pub fn new_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub fn send_server(&self, frame: Vec<u8>) {
        let _ = self.server_tx.send(frame);
    }

    pub fn username(&self) -> &str {
        &self.cfg.username
    }

    pub fn is_sharing(&self) -> bool {
        self.sharing.load(Ordering::Acquire)
    }

    // What others may see: nothing at all while sharing is off
    pub fn shared(&self) -> Arc<SharedIndex> {
        if self.is_sharing() {
            self.cfg.shares.clone()
        } else {
            SharedIndex::new()
        }
    }

    // The task is dropped with the session, wherever it is waiting
    pub fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        tokio::spawn(self.closed.clone().run_until_cancelled_owned(task));
    }

    pub fn advertise_shares(&self) {
        let counts = self.shared().counts();
        let frame = Writer::new().u32(counts.folders).u32(counts.files);
        self.send_server(frame.frame32(35));
    }

    pub fn close_as_replaced(&self) {
        self.close_with(SIGNED_IN_ELSEWHERE);
    }

    pub fn close_with(&self, reason: &str) {
        let _ = self.close_reason.set(reason.to_string());
        self.closed.cancel();
        self.pierces.clear();
        self.addresses.clear();
        self.folders.clear();
        self.upload_replies.clear();
        lock(&self.searches).clear();
        for (_, browse) in lock(&self.browses).drain() {
            browse.cancel.cancel();
        }
    }
}

struct Owner(Arc<Inner>);

impl Drop for Owner {
    fn drop(&mut self) {
        self.0.close_with("shut down");
    }
}

#[derive(Clone)]
pub struct Session {
    owner: Arc<Owner>,
}

impl Session {
    pub(crate) fn inner(&self) -> &Arc<Inner> {
        &self.owner.0
    }

    pub async fn connect(cfg: SessionConfig) -> Result<Self, SlskError> {
        let inner = crate::server::sign_in(cfg).await?;
        Ok(Self {
            owner: Arc::new(Owner(inner)),
        })
    }

    pub fn username(&self) -> &str {
        self.inner().username()
    }

    pub fn is_alive(&self) -> bool {
        !self.inner().closed.is_cancelled()
    }

    pub(crate) fn ensure_alive(&self) -> Result<&Arc<Inner>, SlskError> {
        if self.is_alive() {
            Ok(self.inner())
        } else {
            Err(SlskError::Disconnected)
        }
    }

    pub fn signed_in_elsewhere(&self) -> bool {
        self.close_reason().as_deref() == Some(SIGNED_IN_ELSEWHERE)
    }

    pub fn close_reason(&self) -> Option<String> {
        self.inner().close_reason.get().cloned()
    }

    pub fn listening_port(&self) -> Option<u16> {
        self.inner().listening_port.get().copied()
    }

    pub fn listen_error(&self) -> Option<String> {
        self.inner().listen_error.get().cloned()
    }

    pub fn shutdown(&self) {
        self.inner().close_with("shut down");
    }

    pub fn set_sharing(&self, enabled: bool) {
        let inner = self.inner();
        let was_enabled = inner.sharing.swap(enabled, Ordering::AcqRel);
        if enabled {
            inner.drop_stale_uploads();
            if !was_enabled {
                inner.rejoin_as_root();
            }
        } else {
            inner.drop_all_uploads();
            inner.leave_distributed();
        }
        inner.advertise_shares();
    }

    pub fn set_max_queued_per_user(&self, limit: usize) {
        self.inner().queue_limit.store(limit, Ordering::Relaxed);
    }

    pub fn set_upload_slots(&self, slots: usize) {
        let inner = self.inner();
        inner
            .slots
            .store(slots.clamp(1, MAX_SLOTS), Ordering::Relaxed);
        inner.wake_uploads.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_never_contains_the_password() {
        let cfg = SessionConfig {
            username: "u".into(),
            password: "hunter2".into(),
            server: "s:1".into(),
            listen_port: None,
            proxy: ProxyConnector::direct(),
            shares: SharedIndex::new(),
            upload_slots: 1,
            max_queued_per_user: 1,
            upload_throttle: None,
            browse_timeout: Duration::from_secs(1),
        };
        assert!(!format!("{cfg:?}").contains("hunter2"));
    }
}
