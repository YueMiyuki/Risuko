use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Weak};
use std::time::Duration;

use risuko_http::BoxedIo;
use tokio::io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::sync::mpsc;
use tokio::time::{sleep_until, timeout, Instant};
use tokio_util::sync::CancellationToken;

use crate::error::SlskError;
use crate::requests::CODE_SHARE_LIST;
use crate::session::Inner;
use crate::waiters::lock;
use crate::wire::{MAX_FRAME, MAX_SHARE_LIST};

const PRIMARY_IDLE: Duration = Duration::from_secs(5 * 60);
const SPARE_IDLE: Duration = Duration::from_secs(60);
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_PEERS: usize = 256;
const MAX_LINKS_PER_USER: usize = 4;
const MAX_KNOWN_IPS: usize = 4096;
const OUTBOUND_QUEUE: usize = 64;
const READ_CHUNK: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum LinkOrigin {
    ConnectBack,
    Dialled,
    Accepted,
}

pub(crate) type PeerFrame = Arc<Vec<u8>>;

#[derive(Clone)]
pub(crate) struct PeerLink {
    pub id: u64,
    origin: LinkOrigin,
    pub remote_ip: Option<IpAddr>,
    tx: mpsc::Sender<PeerFrame>,
    pub closed: CancellationToken,
    pub list_in_flight: Arc<AtomicBool>,
    pub folder_in_flight: Arc<AtomicBool>,
}

impl PeerLink {
    pub fn send(&self, frame: Vec<u8>) {
        self.send_shared(Arc::new(frame));
    }

    // A peer that does not drain its queue loses the connection
    pub fn send_shared(&self, frame: PeerFrame) {
        if self.tx.try_send(frame).is_err() {
            self.closed.cancel();
        }
    }

    pub fn is_open(&self) -> bool {
        !self.closed.is_cancelled()
    }

    fn rank(&self, verified_ip: Option<IpAddr>) -> (bool, LinkOrigin, u64) {
        let verified = match self.origin {
            LinkOrigin::Dialled | LinkOrigin::ConnectBack => true,
            LinkOrigin::Accepted => verified_ip.is_some() && self.remote_ip == verified_ip,
        };
        (verified, self.origin, self.id)
    }
}

#[derive(Default)]
pub(crate) struct Peers {
    links: HashMap<String, Vec<PeerLink>>,
    // The address the server reports for a user, to tell impostors apart
    ips: HashMap<String, IpAddr>,
}

impl Peers {
    pub fn primary(&self, user: &str) -> Option<&PeerLink> {
        let verified = self.ips.get(user).copied();
        self.links
            .get(user)?
            .iter()
            .filter(|link| link.is_open())
            .max_by_key(|link| link.rank(verified))
    }

    pub fn is_link_open(&self, user: &str, id: u64) -> bool {
        self.links
            .get(user)
            .is_some_and(|links| links.iter().any(|link| link.id == id && link.is_open()))
    }

    pub fn matches_verified(&self, user: &str, remote_ip: Option<IpAddr>) -> bool {
        match (self.ips.get(user).copied(), remote_ip) {
            (Some(verified), Some(actual)) => verified == actual,
            _ => true,
        }
    }

    pub fn record_ip(&mut self, user: &str, ip: IpAddr, is_busy: impl Fn(&str) -> bool) {
        if self.ips.len() >= MAX_KNOWN_IPS && !self.ips.contains_key(user) {
            self.ips
                .retain(|known, _| self.links.contains_key(known) || is_busy(known));
        }
        self.ips.insert(user.to_string(), ip);
    }

    fn close_all(&self, user: &str) {
        for link in self.links.get(user).into_iter().flatten() {
            link.closed.cancel();
        }
    }

    fn oldest_idle(&self, is_busy: impl Fn(&str) -> bool) -> Option<&str> {
        self.links
            .iter()
            .filter(|(user, _)| !is_busy(user))
            .min_by_key(|(_, links)| links.iter().map(|link| link.id).max())
            .map(|(user, _)| user.as_str())
    }

    fn add(&mut self, user: &str, link: PeerLink) {
        let verified = self.ips.get(user).copied();
        let id = link.id;
        let links = self.links.entry(user.to_string()).or_default();
        links.push(link);
        if links.iter().filter(|link| link.is_open()).count() > MAX_LINKS_PER_USER {
            let weakest = links
                .iter()
                .filter(|link| link.id != id && link.is_open())
                .min_by_key(|link| link.rank(verified));
            if let Some(link) = weakest {
                link.closed.cancel();
            }
        }
    }

    // True when that was the user's last connection
    fn remove(&mut self, user: &str, id: u64) -> bool {
        let Some(links) = self.links.get_mut(user) else {
            return false;
        };
        links.retain(|link| link.id != id);
        if links.is_empty() {
            self.links.remove(user);
            return true;
        }
        false
    }
}

impl Inner {
    pub fn is_busy(&self, user: &str) -> bool {
        lock(&self.downloads).has_user(user)
            || lock(&self.browses).contains_key(user)
            || lock(&self.uploads).has_active(user)
    }

    fn primary_link(&self, user: &str) -> Option<PeerLink> {
        lock(&self.peers).primary(user).cloned()
    }

    pub async fn peer_link(self: &Arc<Self>, user: &str) -> Result<PeerLink, SlskError> {
        if let Some(link) = self.primary_link(user) {
            return Ok(link);
        }
        let gate = {
            let mut dialling = lock(&self.dialling);
            dialling.retain(|_, gate| gate.strong_count() > 0);
            dialling
                .get(user)
                .and_then(Weak::upgrade)
                .unwrap_or_else(|| {
                    let gate = Arc::default();
                    dialling.insert(user.to_string(), Arc::downgrade(&gate));
                    gate
                })
        };
        let _held = gate.lock().await;
        if let Some(link) = self.primary_link(user) {
            return Ok(link);
        }
        match self.open_connection(user, "P").await {
            Ok((stream, remote_ip)) => {
                Ok(self.adopt_peer(user.to_string(), stream, LinkOrigin::Dialled, remote_ip))
            }
            Err(error) => self.primary_link(user).ok_or(error),
        }
    }

    pub fn accept_peer(
        self: &Arc<Self>,
        user: String,
        stream: BoxedIo,
        origin: LinkOrigin,
        remote_ip: Option<IpAddr>,
    ) {
        let is_allowed = {
            let peers = lock(&self.peers);
            let is_expected_ip =
                origin != LinkOrigin::Accepted || peers.matches_verified(&user, remote_ip);
            let has_room = peers.links.len() < MAX_PEERS
                || peers.links.contains_key(&user)
                || peers.oldest_idle(|other| self.is_busy(other)).is_some();
            is_expected_ip && has_room
        };
        if is_allowed {
            self.adopt_peer(user, stream, origin, remote_ip);
        }
    }

    // A newer connection never replaces an older one: the other side may be reading only the older
    fn adopt_peer(
        self: &Arc<Self>,
        user: String,
        stream: BoxedIo,
        origin: LinkOrigin,
        remote_ip: Option<IpAddr>,
    ) -> PeerLink {
        let (tx, frames) = mpsc::channel(OUTBOUND_QUEUE);
        let link = PeerLink {
            id: self.new_id(),
            origin,
            remote_ip,
            tx,
            closed: CancellationToken::new(),
            list_in_flight: Arc::default(),
            folder_in_flight: Arc::default(),
        };
        {
            let mut peers = lock(&self.peers);
            if peers.links.len() >= MAX_PEERS && !peers.links.contains_key(&user) {
                if let Some(victim) = peers.oldest_idle(|other| self.is_busy(other)) {
                    peers.close_all(victim);
                }
            }
            peers.add(&user, link.clone());
        }
        let (reader, writer) = tokio::io::split(stream);
        let worker = link.clone();
        let inner = self.clone();
        tokio::spawn(async move {
            let serve = async {
                tokio::select! {
                    () = inner.read_peer(&user, &worker, reader) => {}
                    () = write_peer(writer, frames) => {}
                }
            };
            tokio::select! {
                () = serve => {}
                () = worker.closed.cancelled() => {}
                () = inner.closed.cancelled() => {}
            }
            worker.closed.cancel();
            inner.peer_closed(&user, worker.id);
        });
        link
    }

    async fn read_peer(
        self: &Arc<Self>,
        user: &str,
        link: &PeerLink,
        mut reader: ReadHalf<BoxedIo>,
    ) {
        let mut pending = Vec::new();
        let mut chunk = vec![0u8; READ_CHUNK];
        let mut heard = Instant::now();
        loop {
            let is_primary = self.primary_link(user).is_some_and(|it| it.id == link.id);
            let idle = if is_primary { PRIMARY_IDLE } else { SPARE_IDLE };
            tokio::select! {
                read = reader.read(&mut chunk) => {
                    let Ok(read @ 1..) = read else { return };
                    heard = Instant::now();
                    pending.extend_from_slice(&chunk[..read]);
                    if !self.drain_frames(user, link, &mut pending).await {
                        return;
                    }
                }
                () = sleep_until(heard + idle) => {
                    let is_primary = self.primary_link(user).is_some_and(|it| it.id == link.id);
                    if !is_primary || !self.is_busy(user) {
                        return;
                    }
                    heard = Instant::now();
                }
            }
        }
    }

    // False when the connection must be dropped
    async fn drain_frames(
        self: &Arc<Self>,
        user: &str,
        link: &PeerLink,
        pending: &mut Vec<u8>,
    ) -> bool {
        loop {
            let Some((head, _)) = pending.split_first_chunk::<4>() else {
                return true;
            };
            let length = u32::from_le_bytes(*head) as usize;
            if length < 4 {
                return false;
            }
            let Some(code) = pending
                .get(4..)
                .and_then(|rest| rest.first_chunk::<4>())
                .map(|code| u32::from_le_bytes(*code))
            else {
                return true;
            };
            let is_wanted_list = code == CODE_SHARE_LIST && lock(&self.browses).contains_key(user);
            let limit = if is_wanted_list {
                MAX_SHARE_LIST
            } else {
                MAX_FRAME
            };
            if length > limit {
                if is_wanted_list {
                    self.refuse_share_list(user);
                }
                return false;
            }
            if is_wanted_list {
                self.note_list_progress(user, link.id, pending.len() - 4, length);
            }
            if pending.len() < 4 + length {
                return true;
            }
            let rest = pending.split_off(4 + length);
            let frame = std::mem::replace(pending, rest);
            self.on_peer_message(user, link, code, frame).await;
        }
    }

    fn peer_closed(&self, user: &str, id: u64) {
        if lock(&self.peers).remove(user, id) {
            lock(&self.downloads).link_lost(user);
        }
    }

    pub fn send_to(&self, user: &str, frame: Vec<u8>) {
        if let Some(link) = self.primary_link(user) {
            link.send(frame);
        }
    }

    pub fn close_link(&self, user: &str, id: u64) {
        let peers = lock(&self.peers);
        let links = peers.links.get(user).into_iter().flatten();
        for link in links.filter(|link| link.id == id) {
            link.closed.cancel();
        }
    }

    pub fn drop_links(&self, user: &str) {
        lock(&self.peers).close_all(user);
    }
}

async fn write_peer(mut writer: WriteHalf<BoxedIo>, mut frames: mpsc::Receiver<PeerFrame>) {
    while let Some(frame) = frames.recv().await {
        let written = timeout(WRITE_TIMEOUT, writer.write_all(&frame)).await;
        if !matches!(written, Ok(Ok(()))) {
            return;
        }
    }
}
