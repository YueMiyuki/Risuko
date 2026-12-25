use std::net::IpAddr;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Weak};
use std::time::Duration;

use risuko_http::BoxedIo;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{interval, sleep_until, timeout, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::error::SlskError;
use crate::session::{lock, DlEvent, Inner, Session, State, MAX_PEERS};
use crate::types::{parse_shared_list, RemoteDir};
use crate::wire::{Writer, MAX_FRAME, MAX_SHARE_LIST};

pub(crate) const CODE_SHARE_LIST_REQUEST: u32 = 4;
pub(crate) const CODE_SHARE_LIST: u32 = 5;

const PRIMARY_IDLE: Duration = Duration::from_secs(5 * 60);
const SPARE_IDLE: Duration = Duration::from_secs(60);
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_LINKS_PER_USER: usize = 4;
const OUTBOUND_QUEUE: usize = 64;
const BROWSE_ATTEMPTS: u32 = 2;
const READ_CHUNK: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum LinkOrigin {
    ConnectBack,
    Dialled,
    Accepted,
}

#[derive(Clone)]
pub(crate) enum PeerFrame {
    Owned(Vec<u8>),
    Shared(Arc<Vec<u8>>),
}

impl AsRef<[u8]> for PeerFrame {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Shared(bytes) => bytes,
        }
    }
}

#[derive(Clone)]
pub(crate) struct PeerLink {
    pub id: u64,
    pub origin: LinkOrigin,
    pub remote_ip: Option<IpAddr>,
    tx: mpsc::Sender<PeerFrame>,
    pub closed: CancellationToken,
    pub list_in_flight: Arc<AtomicBool>,
    pub folder_in_flight: Arc<AtomicBool>,
}

impl PeerLink {
    pub fn send(&self, frame: Vec<u8>) {
        self.send_frame(PeerFrame::Owned(frame));
    }

    pub fn send_shared(&self, frame: Arc<Vec<u8>>) {
        self.send_frame(PeerFrame::Shared(frame));
    }

    fn send_frame(&self, frame: PeerFrame) {
        if self.tx.try_send(frame).is_err() {
            self.closed.cancel();
        }
    }

    pub fn is_open(&self) -> bool {
        !self.closed.is_cancelled()
    }

    pub fn rank(&self, verified_ip: Option<IpAddr>) -> (bool, LinkOrigin, u64) {
        let verified = match self.origin {
            LinkOrigin::Dialled | LinkOrigin::ConnectBack => true,
            LinkOrigin::Accepted => verified_ip.is_some() && self.remote_ip == verified_ip,
        };
        (verified, self.origin, self.id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowseStage {
    Connecting,
    Waiting,
    Receiving { received: u64, total: u64 },
    Reading,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ListError {
    Malformed,
    TooLarge,
}

impl From<ListError> for SlskError {
    fn from(error: ListError) -> Self {
        match error {
            ListError::Malformed => SlskError::Malformed("the shared list could not be read"),
            ListError::TooLarge => SlskError::ShareListTooLarge,
        }
    }
}

pub(crate) type ListReply = Result<Vec<RemoteDir>, SlskError>;

pub(crate) struct Browse {
    // A list parsed for an earlier request must not complete a later one
    pub generation: u64,
    pub waiters: Vec<(u64, oneshot::Sender<ListReply>)>,
    pub stage: BrowseStage,
    pub receiving_on: Option<u64>,
    pub driver_tx: Option<oneshot::Sender<Result<Vec<RemoteDir>, ListError>>>,
    pub cancel: CancellationToken,
}

enum Waited {
    Done(Result<Vec<RemoteDir>, SlskError>),
    Closed,
    Stalled,
}

impl State {
    pub fn primary(&self, user: &str) -> Option<&PeerLink> {
        let verified = self.peer_ips.get(user).copied();
        self.peers
            .get(user)?
            .iter()
            .filter(|link| !link.closed.is_cancelled())
            .max_by_key(|link| link.rank(verified))
    }

    fn take_browse(&mut self, user: &str, generation: u64) -> Option<Browse> {
        if self.browses.get(user)?.generation != generation {
            return None;
        }
        self.browses.remove(user)
    }

    pub fn in_use(&self, user: &str) -> bool {
        self.downloads.keys().any(|(owner, _)| owner == user)
            || self.browses.contains_key(user)
            || self.active.values().any(|item| item.user == user)
    }

    pub fn peer_matches_verified(&self, user: &str, remote_ip: Option<IpAddr>) -> bool {
        match (self.peer_ips.get(user).copied(), remote_ip) {
            (Some(verified), Some(actual)) => verified == actual,
            _ => true,
        }
    }

    pub fn record_peer_ip(&mut self, user: String, ip: IpAddr) {
        if self.peer_ips.len() >= 4096 && !self.peer_ips.contains_key(&user) {
            let live: std::collections::HashSet<String> = self
                .peers
                .keys()
                .chain(self.downloads.keys().map(|(u, _)| u))
                .chain(self.browses.keys())
                .cloned()
                .collect();
            self.peer_ips.retain(|k, _| live.contains(k));
            if self.peer_ips.len() >= 4096 {
                let drop_n = self.peer_ips.len() / 2;
                let victims: Vec<String> = self.peer_ips.keys().take(drop_n).cloned().collect();
                for victim in victims {
                    self.peer_ips.remove(&victim);
                }
            }
        }
        self.peer_ips.insert(user, ip);
    }

    fn evict_idle_peer(&mut self, keep_user: &str) -> bool {
        let victim = self
            .peers
            .iter()
            .filter(|(user, _)| user.as_str() != keep_user && !self.in_use(user))
            .min_by_key(|(_, links)| links.iter().map(|link| link.id).max().unwrap_or(0))
            .map(|(user, _)| user.clone());
        let Some(victim) = victim else {
            return false;
        };
        if let Some(links) = self.peers.get(&victim) {
            for link in links {
                link.closed.cancel();
            }
        }
        true
    }
}

impl Inner {
    pub async fn peer_link(self: &Arc<Self>, user: &str) -> Result<PeerLink, SlskError> {
        if let Some(link) = lock(&self.state).primary(user) {
            return Ok(link.clone());
        }
        let gate = {
            let mut locks = lock(&self.peer_locks);
            if locks.len() > 64 {
                locks.retain(|_, weak| weak.strong_count() > 0);
            }
            if let Some(existing) = locks.get(user).and_then(Weak::upgrade) {
                existing
            } else {
                let created = Arc::new(tokio::sync::Mutex::new(()));
                locks.insert(user.to_string(), Arc::downgrade(&created));
                created
            }
        };
        let _held = gate.lock().await;
        if let Some(link) = lock(&self.state).primary(user) {
            return Ok(link.clone());
        }
        match self.open_connection(user, "P").await {
            Ok((stream, remote_ip)) => {
                Ok(self.adopt_peer(user.to_string(), stream, LinkOrigin::Dialled, remote_ip))
            }
            Err(error) => lock(&self.state).primary(user).cloned().ok_or(error),
        }
    }

    // A newer connection never replaces an older one: the other side may be reading only the older
    pub fn adopt_peer(
        self: &Arc<Self>,
        user: String,
        stream: BoxedIo,
        origin: LinkOrigin,
        remote_ip: Option<IpAddr>,
    ) -> PeerLink {
        let (tx, rx) = mpsc::channel(OUTBOUND_QUEUE);
        let link = PeerLink {
            id: self.new_id(),
            origin,
            remote_ip,
            tx,
            closed: CancellationToken::new(),
            list_in_flight: Arc::new(AtomicBool::new(false)),
            folder_in_flight: Arc::new(AtomicBool::new(false)),
        };
        {
            let mut state = lock(&self.state);
            if state.peers.len() >= MAX_PEERS && !state.peers.contains_key(&user) {
                state.evict_idle_peer(&user);
            }
            let verified = state.peer_ips.get(&user).copied();
            let links = state.peers.entry(user.clone()).or_default();
            links.push(link.clone());
            let live_count = links.iter().filter(|other| other.is_open()).count();
            if live_count > MAX_LINKS_PER_USER {
                let weakest = links
                    .iter()
                    .filter(|other| other.id != link.id && other.is_open())
                    .min_by_key(|other| other.rank(verified));
                if let Some(other) = weakest {
                    other.closed.cancel();
                }
            }
        }
        let inner = self.clone();
        let worker = link.clone();
        tokio::spawn(async move { inner.run_peer(user, stream, worker, rx).await });
        link
    }

    async fn run_peer(
        self: Arc<Self>,
        user: String,
        stream: BoxedIo,
        link: PeerLink,
        mut rx: mpsc::Receiver<PeerFrame>,
    ) {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let broken = link.closed.clone();
        let writer_task = tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                let written = timeout(WRITE_TIMEOUT, writer.write_all(frame.as_ref())).await;
                if !matches!(written, Ok(Ok(()))) {
                    broken.cancel();
                    break;
                }
            }
            let _ = writer.shutdown().await;
        });
        let mut pending = Vec::new();
        let mut chunk = vec![0u8; READ_CHUNK];
        let mut heard = Instant::now();
        loop {
            let idle = self.idle_limit(&user, link.id);
            tokio::select! {
                read = reader.read(&mut chunk) => {
                    let Ok(read @ 1..) = read else { break };
                    heard = Instant::now();
                    pending.extend_from_slice(&chunk[..read]);
                    if !self.drain_frames(&user, &link, &mut pending) {
                        break;
                    }
                }
                () = sleep_until(heard + idle) => {
                    let keep = {
                        let state = lock(&self.state);
                        state.primary(&user).is_some_and(|primary| primary.id == link.id)
                            && state.in_use(&user)
                    };
                    if !keep {
                        break;
                    }
                    heard = Instant::now();
                }
                () = link.closed.cancelled() => break,
                () = self.closed.cancelled() => break,
            }
        }
        writer_task.abort();
        link.closed.cancel();
        self.peer_closed(&user, link.id);
    }

    fn idle_limit(&self, user: &str, id: u64) -> Duration {
        let primary = lock(&self.state).primary(user).map(|link| link.id);
        if primary == Some(id) {
            PRIMARY_IDLE
        } else {
            SPARE_IDLE
        }
    }

    fn drain_frames(self: &Arc<Self>, user: &str, link: &PeerLink, pending: &mut Vec<u8>) -> bool {
        loop {
            let Some(length) = read_u32(pending, 0) else {
                return true;
            };
            let length = length as usize;
            if length < 4 {
                return false;
            }
            let Some(code) = read_u32(pending, 4) else {
                return true;
            };
            let wanted_list =
                code == CODE_SHARE_LIST && lock(&self.state).browses.contains_key(user);
            let limit = if wanted_list {
                MAX_SHARE_LIST
            } else {
                MAX_FRAME
            };
            if length > limit {
                if let Some(generation) =
                    wanted_list.then(|| self.browse_generation(user)).flatten()
                {
                    self.deliver_browse_list(user, generation, Err(ListError::TooLarge));
                }
                return false;
            }
            if wanted_list {
                self.note_received(user, link.id, pending.len() - 4, length);
            }
            if pending.len() < 4 + length {
                return true;
            }
            let rest = pending.split_off(4 + length);
            let frame = std::mem::replace(pending, rest);
            self.on_peer_message(user, link, code, frame);
        }
    }

    fn peer_closed(&self, user: &str, id: u64) {
        let slots = {
            let mut state = lock(&self.state);
            let Some(links) = state.peers.get_mut(user) else {
                return;
            };
            links.retain(|link| link.id != id);
            if !links.is_empty() {
                return;
            }
            state.peers.remove(user);
            state
                .downloads
                .iter()
                .filter(|((owner, _), _)| owner == user)
                .map(|(_, slot)| slot.tx.clone())
                .collect::<Vec<_>>()
        };
        for slot in slots {
            let _ = slot.send(DlEvent::LinkLost);
        }
    }

    pub fn send_to(&self, user: &str, frame: Vec<u8>) {
        if let Some(link) = lock(&self.state).primary(user) {
            link.send(frame);
        }
    }

    pub fn close_link(&self, user: &str, id: u64) {
        if let Some(links) = lock(&self.state).peers.get(user) {
            for link in links.iter().filter(|link| link.id == id) {
                link.closed.cancel();
            }
        }
    }

    fn drop_links(&self, user: &str) {
        if let Some(links) = lock(&self.state).peers.get(user) {
            for link in links {
                link.closed.cancel();
            }
        }
    }

    fn set_stage(&self, user: &str, generation: u64, stage: BrowseStage) {
        if let Some(browse) = lock(&self.state)
            .browses
            .get_mut(user)
            .filter(|b| b.generation == generation)
        {
            browse.stage = stage;
            browse.receiving_on = None;
        }
    }

    fn note_received(&self, user: &str, link: u64, received: usize, total: usize) {
        if let Some(browse) = lock(&self.state).browses.get_mut(user) {
            if matches!(browse.stage, BrowseStage::Reading) {
                return;
            }
            browse.receiving_on = Some(link);
            browse.stage = BrowseStage::Receiving {
                received: received.min(total) as u64,
                total: total as u64,
            };
        }
    }

    fn browse_generation(&self, user: &str) -> Option<u64> {
        lock(&self.state)
            .browses
            .get(user)
            .map(|browse| browse.generation)
    }

    fn deliver_browse_list(
        &self,
        user: &str,
        generation: u64,
        reply: Result<Vec<RemoteDir>, ListError>,
    ) {
        let sender = lock(&self.state)
            .browses
            .get_mut(user)
            .filter(|browse| browse.generation == generation)
            .and_then(|browse| browse.driver_tx.take());
        if let Some(tx) = sender {
            let _ = tx.send(reply);
        }
    }

    fn finish_browse(&self, user: &str, generation: u64, reply: ListReply) {
        let browse = lock(&self.state).take_browse(user, generation);
        let Some(browse) = browse else {
            return;
        };
        for (_, waiter) in browse.waiters {
            let _ = waiter.send(match &reply {
                Ok(dirs) => Ok(dirs.clone()),
                Err(error) => Err(clone_browse_error(error)),
            });
        }
    }

    pub fn on_shared_list(self: &Arc<Self>, user: &str, frame: Vec<u8>) {
        // One lock, so a browse registered in between cannot take on the Reading stage
        let Some(generation) = lock(&self.state).browses.get_mut(user).and_then(|browse| {
            if matches!(browse.stage, BrowseStage::Reading) {
                return None;
            }
            browse.stage = BrowseStage::Reading;
            browse.receiving_on = None;
            Some(browse.generation)
        }) else {
            return;
        };
        let inner = self.clone();
        let user = user.to_string();
        tokio::spawn(async move {
            let Ok(_permit) = inner.parse_permits.clone().acquire_owned().await else {
                return;
            };
            let parse_user = user.clone();
            let reply = tokio::task::spawn_blocking(move || {
                parse_shared_list(&frame[8..]).map_err(|error| {
                    tracing::debug!("[slsk] unreadable share list from {parse_user}: {error}");
                    match error {
                        SlskError::Malformed(
                            "compressed payload too large" | "the file list is too large",
                        )
                        | SlskError::ShareListTooLarge => ListError::TooLarge,
                        _ => ListError::Malformed,
                    }
                })
            })
            .await
            .unwrap_or(Err(ListError::Malformed));
            inner.deliver_browse_list(&user, generation, reply);
        });
    }

    async fn run_browse_driver(
        self: Arc<Self>,
        user: String,
        generation: u64,
        mut reply: oneshot::Receiver<Result<Vec<RemoteDir>, ListError>>,
        cancel: CancellationToken,
    ) {
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => Err(SlskError::Cancelled),
            () = self.closed.cancelled() => Err(SlskError::Disconnected),
            result = self.request_share_list(&user, generation, &mut reply) => result,
        };
        self.finish_browse(&user, generation, result);
    }

    async fn request_share_list(
        self: &Arc<Self>,
        user: &str,
        generation: u64,
        reply: &mut oneshot::Receiver<Result<Vec<RemoteDir>, ListError>>,
    ) -> Result<Vec<RemoteDir>, SlskError> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            self.set_stage(user, generation, BrowseStage::Connecting);
            let link = self.peer_link(user).await?;
            self.set_stage(user, generation, BrowseStage::Waiting);
            link.send(Writer::new().frame32(CODE_SHARE_LIST_REQUEST));
            match self.await_share_list(user, &link, reply).await {
                Waited::Done(result) => return result,
                Waited::Closed if attempt < BROWSE_ATTEMPTS => {}
                Waited::Closed => return Err(SlskError::Closed(user.to_string())),
                Waited::Stalled => {
                    self.drop_links(user);
                    if attempt >= BROWSE_ATTEMPTS {
                        return Err(SlskError::Timeout("waiting for the share list"));
                    }
                }
            }
        }
    }

    async fn await_share_list(
        &self,
        user: &str,
        link: &PeerLink,
        reply: &mut oneshot::Receiver<Result<Vec<RemoteDir>, ListError>>,
    ) -> Waited {
        let limit = self.cfg.browse_timeout;
        let step = (limit / 20).clamp(Duration::from_millis(20), Duration::from_millis(500));
        let mut tick = interval(step);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut progress = 0;
        let mut since = Instant::now();
        let mut watched_id = link.id;
        let mut watched_closed = link.closed.clone();
        loop {
            let receiving_link_closed = watched_closed.clone();
            tokio::select! {
                answer = &mut *reply => {
                    return Waited::Done(match answer {
                        Ok(answer) => answer.map_err(SlskError::from),
                        Err(_) => Err(SlskError::Disconnected),
                    });
                }
                () = receiving_link_closed.cancelled() => {
                    let next_watch = {
                        let state = lock(&self.state);
                        let Some(browse) = state.browses.get(user) else {
                            return Waited::Closed;
                        };
                        match browse.stage {
                            BrowseStage::Reading => None,
                            BrowseStage::Receiving { .. } if browse.receiving_on == Some(watched_id) => {
                                return Waited::Closed;
                            }
                            BrowseStage::Receiving { .. } => browse.receiving_on.and_then(|rid| {
                                state.peers.get(user)?.iter().find(|l| l.id == rid).map(|l| (l.id, l.closed.clone()))
                            }),
                            BrowseStage::Connecting | BrowseStage::Waiting => {
                                return Waited::Closed;
                            }
                        }
                    };
                    if let Some((next_id, next_closed)) = next_watch {
                        watched_id = next_id;
                        watched_closed = next_closed;
                    } else {
                        // Reading in progress; wait on reply or tick without spinning on cancelled token
                        watched_closed = CancellationToken::new();
                    }
                }
                () = self.closed.cancelled() => return Waited::Done(Err(SlskError::Disconnected)),
                _ = tick.tick() => {
                    let (stage, receiving_on) = {
                        let state = lock(&self.state);
                        match state.browses.get(user) {
                            Some(browse) => (Some(browse.stage), browse.receiving_on),
                            None => (None, None),
                        }
                    };
                    if let Some(rid) = receiving_on {
                        if rid != watched_id {
                            if let Some(next_closed) = lock(&self.state)
                                .peers
                                .get(user)
                                .and_then(|links| links.iter().find(|l| l.id == rid))
                                .map(|l| l.closed.clone())
                            {
                                watched_id = rid;
                                watched_closed = next_closed;
                            } else {
                                return Waited::Closed;
                            }
                        }
                    }
                    match stage {
                        Some(BrowseStage::Receiving { received, .. }) if received != progress => {
                            progress = received;
                            since = Instant::now();
                        }
                        Some(BrowseStage::Reading) => since = Instant::now(),
                        _ => {}
                    }
                    if since.elapsed() > limit {
                        return Waited::Stalled;
                    }
                }
            }
        }
    }
}

fn clone_browse_error(error: &SlskError) -> SlskError {
    match error {
        SlskError::Io(io) => SlskError::Io(std::io::Error::new(io.kind(), io.to_string())),
        SlskError::Malformed(msg) => SlskError::Malformed(msg),
        SlskError::LoginRejected(msg) => SlskError::LoginRejected(msg.clone()),
        SlskError::Disconnected => SlskError::Disconnected,
        SlskError::PeerUnreachable(user) => SlskError::PeerUnreachable(user.clone()),
        SlskError::SameNetwork(user) => SlskError::SameNetwork(user.clone()),
        SlskError::UserOffline(user) => SlskError::UserOffline(user.clone()),
        SlskError::Denied(msg) => SlskError::Denied(msg.clone()),
        SlskError::Timeout(msg) => SlskError::Timeout(msg),
        SlskError::Closed(user) => SlskError::Closed(user.clone()),
        SlskError::ShareListTooLarge => SlskError::ShareListTooLarge,
        SlskError::Cancelled => SlskError::Cancelled,
        SlskError::Invalid(msg) => SlskError::Invalid(msg.clone()),
    }
}

struct BrowseGuard {
    inner: Arc<Inner>,
    user: String,
    id: u64,
}

impl Drop for BrowseGuard {
    fn drop(&mut self) {
        let drop_info = {
            let mut state = lock(&self.inner.state);
            let Some(browse) = state.browses.get_mut(&self.user) else {
                return;
            };
            browse.waiters.retain(|(id, _)| *id != self.id);
            if !browse.waiters.is_empty() {
                return;
            }
            let receiving = matches!(browse.stage, BrowseStage::Receiving { .. });
            let cancel = browse.cancel.clone();
            state.browses.remove(&self.user);
            Some((receiving, cancel))
        };
        if let Some((receiving, cancel)) = drop_info {
            cancel.cancel();
            if receiving {
                self.inner.drop_links(&self.user);
            }
        }
    }
}

impl Session {
    pub async fn browse(&self, user: &str) -> Result<Vec<RemoteDir>, SlskError> {
        if !self.is_alive() {
            return Err(SlskError::Disconnected);
        }
        let inner = self.inner();
        let id = inner.new_id();
        let (tx, rx) = oneshot::channel();
        let driver = {
            let mut state = lock(&inner.state);
            if let Some(browse) = state.browses.get_mut(user) {
                browse.waiters.push((id, tx));
                None
            } else {
                let generation = inner.new_id();
                let (driver_tx, driver_rx) = oneshot::channel();
                let cancel = CancellationToken::new();
                state.browses.insert(
                    user.to_string(),
                    Browse {
                        generation,
                        waiters: vec![(id, tx)],
                        stage: BrowseStage::Connecting,
                        receiving_on: None,
                        driver_tx: Some(driver_tx),
                        cancel: cancel.clone(),
                    },
                );
                Some((generation, driver_rx, cancel))
            }
        };
        if let Some((generation, driver_rx, cancel)) = driver {
            let driver_inner = inner.clone();
            let driver_user = user.to_string();
            tokio::spawn(async move {
                driver_inner
                    .run_browse_driver(driver_user, generation, driver_rx, cancel)
                    .await;
            });
        }
        let _guard = BrowseGuard {
            inner: inner.clone(),
            user: user.to_string(),
            id,
        };
        tokio::select! {
            biased;
            () = inner.closed.cancelled() => Err(SlskError::Disconnected),
            result = rx => match result {
                Ok(result) => result,
                Err(_) => Err(SlskError::Disconnected),
            },
        }
    }

    pub fn browse_stage(&self, user: &str) -> Option<BrowseStage> {
        lock(&self.inner().state)
            .browses
            .get(user)
            .map(|browse| browse.stage)
    }
}

fn read_u32(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at + 4)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_list_cannot_complete_a_newer_browse() {
        let mut state = State::default();
        state.browses.insert(
            "bob".into(),
            Browse {
                generation: 2,
                waiters: Vec::new(),
                stage: BrowseStage::Waiting,
                receiving_on: None,
                driver_tx: None,
                cancel: CancellationToken::new(),
            },
        );
        assert!(state.take_browse("bob", 1).is_none());
        assert!(state.browses.contains_key("bob"));
        assert!(state.take_browse("bob", 2).is_some());
    }
}
