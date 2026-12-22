use std::sync::Arc;
use std::time::Duration;

use risuko_http::BoxedIo;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{interval, sleep_until, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::error::SlskError;
use crate::session::{lock, DlEvent, Inner, Session, State};
use crate::types::{parse_shared_list, RemoteDir};
use crate::wire::{Writer, MAX_FRAME, MAX_SHARE_LIST};

pub(crate) const CODE_SHARE_LIST_REQUEST: u32 = 4;
pub(crate) const CODE_SHARE_LIST: u32 = 5;

const PRIMARY_IDLE: Duration = Duration::from_secs(5 * 60);
const SPARE_IDLE: Duration = Duration::from_secs(60);
const MAX_LINKS_PER_USER: usize = 4;
const BROWSE_ATTEMPTS: u32 = 2;
const READ_CHUNK: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum LinkOrigin {
    ConnectBack,
    Dialled,
    Accepted,
}

#[derive(Clone)]
pub(crate) struct PeerLink {
    pub id: u64,
    origin: LinkOrigin,
    tx: mpsc::UnboundedSender<Vec<u8>>,
    closed: CancellationToken,
}

impl PeerLink {
    pub fn send(&self, frame: Vec<u8>) {
        let _ = self.tx.send(frame);
    }

    pub fn is_open(&self) -> bool {
        !self.closed.is_cancelled()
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

type ListReply = Result<Vec<RemoteDir>, ListError>;

pub(crate) struct Browse {
    // A list parsed for an earlier request must not complete a later one
    generation: u64,
    waiters: Vec<(u64, oneshot::Sender<ListReply>)>,
    stage: BrowseStage,
    receiving_on: Option<u64>,
}

enum Waited {
    Done(Result<Vec<RemoteDir>, SlskError>),
    Closed,
    Stalled,
}

impl State {
    pub fn primary(&self, user: &str) -> Option<&PeerLink> {
        self.peers
            .get(user)?
            .iter()
            .filter(|link| !link.closed.is_cancelled())
            .max_by_key(|link| (link.origin, link.id))
    }

    fn take_browse(&mut self, user: &str, generation: u64) -> Option<Browse> {
        if self.browses.get(user)?.generation != generation {
            return None;
        }
        self.browses.remove(user)
    }

    fn in_use(&self, user: &str) -> bool {
        self.downloads.keys().any(|(owner, _)| owner == user)
            || self.browses.contains_key(user)
            || self.active.values().any(|item| item.user == user)
    }
}

impl Inner {
    pub async fn peer_link(self: &Arc<Self>, user: &str) -> Result<PeerLink, SlskError> {
        if let Some(link) = lock(&self.state).primary(user) {
            return Ok(link.clone());
        }
        let gate = lock(&self.peer_locks)
            .entry(user.to_string())
            .or_default()
            .clone();
        let _held = gate.lock().await;
        if let Some(link) = lock(&self.state).primary(user) {
            return Ok(link.clone());
        }
        match self.open_connection(user, "P").await {
            Ok(stream) => Ok(self.adopt_peer(user.to_string(), stream, LinkOrigin::Dialled)),
            Err(error) => lock(&self.state).primary(user).cloned().ok_or(error),
        }
    }

    // A newer connection never replaces an older one: the other side may be reading only the older
    pub fn adopt_peer(
        self: &Arc<Self>,
        user: String,
        stream: BoxedIo,
        origin: LinkOrigin,
    ) -> PeerLink {
        let (tx, rx) = mpsc::unbounded_channel();
        let link = PeerLink {
            id: self.new_id(),
            origin,
            tx,
            closed: CancellationToken::new(),
        };
        {
            let mut state = lock(&self.state);
            let links = state.peers.entry(user.clone()).or_default();
            links.push(link.clone());
            if links.len() > MAX_LINKS_PER_USER {
                let weakest = links
                    .iter()
                    .filter(|other| other.id != link.id)
                    .min_by_key(|other| (other.origin, other.id));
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
        mut rx: mpsc::UnboundedReceiver<Vec<u8>>,
    ) {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let broken = link.closed.clone();
        let writer_task = tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                if writer.write_all(&frame).await.is_err() {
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
                    self.finish_browse(user, generation, Err(ListError::TooLarge));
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
            let mut frame = std::mem::replace(pending, rest);
            frame.drain(..4);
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

    fn set_stage(&self, user: &str, stage: BrowseStage) {
        if let Some(browse) = lock(&self.state).browses.get_mut(user) {
            browse.stage = stage;
            browse.receiving_on = None;
        }
    }

    fn note_received(&self, user: &str, link: u64, received: usize, total: usize) {
        if let Some(browse) = lock(&self.state).browses.get_mut(user) {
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

    fn finish_browse(&self, user: &str, generation: u64, reply: ListReply) {
        let browse = lock(&self.state).take_browse(user, generation);
        let Some(browse) = browse else {
            return;
        };
        for (_, waiter) in browse.waiters {
            let _ = waiter.send(reply.clone());
        }
    }

    pub fn on_shared_list(self: &Arc<Self>, user: &str, frame: Vec<u8>) {
        // One lock, so a browse registered in between cannot take on the Reading stage
        let Some(generation) = lock(&self.state).browses.get_mut(user).map(|browse| {
            browse.stage = BrowseStage::Reading;
            browse.receiving_on = None;
            browse.generation
        }) else {
            return;
        };
        let inner = self.clone();
        let user = user.to_string();
        tokio::task::spawn_blocking(move || {
            let reply = parse_shared_list(&frame[4..]).map_err(|error| {
                tracing::debug!("[slsk] unreadable share list from {user}: {error}");
                ListError::Malformed
            });
            inner.finish_browse(&user, generation, reply);
        });
    }

    async fn request_share_list(
        self: &Arc<Self>,
        user: &str,
        reply: &mut oneshot::Receiver<ListReply>,
    ) -> Result<Vec<RemoteDir>, SlskError> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            self.set_stage(user, BrowseStage::Connecting);
            let link = self.peer_link(user).await?;
            self.set_stage(user, BrowseStage::Waiting);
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
        reply: &mut oneshot::Receiver<ListReply>,
    ) -> Waited {
        let limit = self.cfg.browse_timeout;
        let step = (limit / 20).clamp(Duration::from_millis(20), Duration::from_millis(500));
        let mut tick = interval(step);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut progress = 0;
        let mut since = Instant::now();
        let mut watching = true;
        loop {
            tokio::select! {
                answer = &mut *reply => {
                    return Waited::Done(match answer {
                        Ok(answer) => answer.map_err(SlskError::from),
                        Err(_) => Err(SlskError::Disconnected),
                    });
                }
                () = link.closed.cancelled(), if watching => {
                    watching = false;
                    let lost = lock(&self.state).browses.get(user).is_some_and(|browse| {
                        match browse.stage {
                            BrowseStage::Reading => false,
                            BrowseStage::Receiving { .. } => browse.receiving_on == Some(link.id),
                            BrowseStage::Connecting | BrowseStage::Waiting => true,
                        }
                    });
                    if lost {
                        return Waited::Closed;
                    }
                }
                () = self.closed.cancelled() => return Waited::Done(Err(SlskError::Disconnected)),
                _ = tick.tick() => {
                    match lock(&self.state).browses.get(user).map(|browse| browse.stage) {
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

struct BrowseGuard {
    inner: Arc<Inner>,
    user: String,
    id: u64,
}

impl Drop for BrowseGuard {
    fn drop(&mut self) {
        let receiving = {
            let mut state = lock(&self.inner.state);
            let Some(browse) = state.browses.get_mut(&self.user) else {
                return;
            };
            browse.waiters.retain(|(id, _)| *id != self.id);
            if !browse.waiters.is_empty() {
                return;
            }
            let receiving = matches!(browse.stage, BrowseStage::Receiving { .. });
            state.browses.remove(&self.user);
            receiving
        };
        if receiving {
            self.inner.drop_links(&self.user);
        }
    }
}

impl Session {
    pub async fn browse(&self, user: &str) -> Result<Vec<RemoteDir>, SlskError> {
        if !self.is_alive() {
            return Err(SlskError::Disconnected);
        }
        let inner = &self.inner;
        let id = inner.new_id();
        let (tx, mut rx) = oneshot::channel();
        {
            let mut state = lock(&inner.state);
            let browse = state
                .browses
                .entry(user.to_string())
                .or_insert_with(|| Browse {
                    generation: inner.new_id(),
                    waiters: Vec::new(),
                    stage: BrowseStage::Connecting,
                    receiving_on: None,
                });
            browse.waiters.push((id, tx));
        }
        let _guard = BrowseGuard {
            inner: inner.clone(),
            user: user.to_string(),
            id,
        };
        inner.request_share_list(user, &mut rx).await
    }

    pub fn browse_stage(&self, user: &str) -> Option<BrowseStage> {
        lock(&self.inner.state)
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
            },
        );
        assert!(state.take_browse("bob", 1).is_none());
        assert!(state.browses.contains_key("bob"));
        assert!(state.take_browse("bob", 2).is_some());
    }
}
