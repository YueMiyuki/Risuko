use std::sync::Arc;
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::time::{interval, timeout, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::error::SlskError;
use crate::links::PeerLink;
use crate::session::{Inner, Session};
use crate::types::{parse_folder_contents, parse_shared_list, RemoteDir, RemoteFile};
use crate::waiters::lock;
use crate::wire::Writer;

const BROWSE_ATTEMPTS: u32 = 2;
const FOLDER_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowseStage {
    Connecting,
    Waiting,
    Receiving { received: u64, total: u64 },
    Reading,
}

type ListReply = Result<Vec<RemoteDir>, SlskError>;

// One request for a user's list, shared by everybody who asks while it runs
pub(crate) struct Browse {
    waiters: Vec<(u64, oneshot::Sender<ListReply>)>,
    stage: BrowseStage,
    receiving_on: Option<u64>,
    // Taken by the list that arrives, so a late one cannot complete a newer browse
    list: Option<oneshot::Sender<ListReply>>,
    pub cancel: CancellationToken,
}

enum Waited {
    Done(ListReply),
    Closed,
    Stalled,
}

struct BrowseWaiter<'a> {
    inner: &'a Inner,
    user: &'a str,
    id: u64,
}

impl Drop for BrowseWaiter<'_> {
    fn drop(&mut self) {
        let abandoned = {
            let mut browses = lock(&self.inner.browses);
            let Some(browse) = browses.get_mut(self.user) else {
                return;
            };
            let before = browse.waiters.len();
            browse.waiters.retain(|(id, _)| *id != self.id);
            // A browse started after ours finished is not ours to stop
            if browse.waiters.len() == before || !browse.waiters.is_empty() {
                return;
            }
            browse.cancel.cancel();
            browses.remove(self.user)
        };
        if abandoned.is_some_and(|it| matches!(it.stage, BrowseStage::Receiving { .. })) {
            self.inner.drop_links(self.user);
        }
    }
}

pub fn flatten(dirs: &[RemoteDir]) -> Vec<RemoteFile> {
    dirs.iter()
        .flat_map(|dir| dir.files.iter().cloned())
        .collect()
}

impl Session {
    pub async fn browse(&self, user: &str) -> Result<Vec<RemoteDir>, SlskError> {
        let inner = self.ensure_alive()?;
        let id = inner.new_id();
        let (tx, reply) = oneshot::channel();
        match lock(&inner.browses).entry(user.to_string()) {
            std::collections::hash_map::Entry::Occupied(mut browse) => {
                browse.get_mut().waiters.push((id, tx));
            }
            std::collections::hash_map::Entry::Vacant(slot) => {
                let (list, list_rx) = oneshot::channel();
                let cancel = CancellationToken::new();
                slot.insert(Browse {
                    waiters: vec![(id, tx)],
                    stage: BrowseStage::Connecting,
                    receiving_on: None,
                    list: Some(list),
                    cancel: cancel.clone(),
                });
                inner.spawn(
                    inner
                        .clone()
                        .drive_browse(user.to_string(), list_rx, cancel),
                );
            }
        }
        let _waiter = BrowseWaiter { inner, user, id };
        // A session that closed while the browse was being set up never answers it
        let reply = inner.closed.run_until_cancelled(reply).await;
        reply
            .and_then(Result::ok)
            .unwrap_or(Err(SlskError::Disconnected))
    }

    pub fn browse_stage(&self, user: &str) -> Option<BrowseStage> {
        lock(&self.inner().browses)
            .get(user)
            .map(|browse| browse.stage)
    }

    pub async fn folder_contents(
        &self,
        user: &str,
        folder: &str,
    ) -> Result<Vec<RemoteDir>, SlskError> {
        let inner = self.ensure_alive()?;
        let link = inner.peer_link(user).await?;
        let token = inner.new_token();
        let mut waiting = inner.folders.wait((user.to_string(), token));
        link.send(Writer::new().u32(token).str(folder).frame32(36));
        tokio::select! {
            biased;
            () = inner.closed.cancelled() => Err(SlskError::Disconnected),
            () = link.closed.cancelled() => Err(SlskError::Closed(user.to_string())),
            reply = timeout(FOLDER_TIMEOUT, &mut waiting.answer) => match reply {
                Ok(dirs) => dirs.map_err(|_| SlskError::Disconnected),
                Err(_) => {
                    inner.close_link(user, link.id);
                    Err(SlskError::Timeout("waiting for the folder contents"))
                }
            },
        }
    }
}

impl Inner {
    async fn drive_browse(
        self: Arc<Self>,
        user: String,
        mut list: oneshot::Receiver<ListReply>,
        cancel: CancellationToken,
    ) {
        let request = self.request_share_list(&user, &mut list);
        let Some(reply) = cancel.run_until_cancelled(request).await else {
            return;
        };
        let browse = {
            let mut browses = lock(&self.browses);
            if cancel.is_cancelled() {
                return;
            }
            browses.remove(&user)
        };
        let Some(mut waiters) = browse.map(|browse| browse.waiters) else {
            return;
        };
        // The list can be large: only the waiters before the last get a copy
        let last = waiters.pop();
        for (_, waiter) in waiters {
            let _ = waiter.send(reply.clone());
        }
        if let Some((_, waiter)) = last {
            let _ = waiter.send(reply);
        }
    }

    async fn request_share_list(
        self: &Arc<Self>,
        user: &str,
        list: &mut oneshot::Receiver<ListReply>,
    ) -> ListReply {
        let mut attempt = 0;
        loop {
            attempt += 1;
            self.set_browse_stage(user, BrowseStage::Connecting);
            let link = self.peer_link(user).await?;
            self.set_browse_stage(user, BrowseStage::Waiting);
            link.send(Writer::new().frame32(4));
            let error = match self.await_share_list(user, &link, list).await {
                Waited::Done(reply) => return reply,
                Waited::Closed => SlskError::Closed(user.to_string()),
                Waited::Stalled => {
                    self.drop_links(user);
                    SlskError::Timeout("waiting for the share list")
                }
            };
            if attempt >= BROWSE_ATTEMPTS {
                return Err(error);
            }
        }
    }

    // The limit is on silence, not on the whole list: a large one may take much longer
    async fn await_share_list(
        &self,
        user: &str,
        link: &PeerLink,
        list: &mut oneshot::Receiver<ListReply>,
    ) -> Waited {
        let limit = self.cfg.browse_timeout;
        let step = (limit / 20).clamp(Duration::from_millis(20), Duration::from_millis(500));
        let mut tick = interval(step);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut progress = 0;
        let mut since = Instant::now();
        loop {
            tokio::select! {
                biased;
                reply = &mut *list => {
                    return Waited::Done(reply.unwrap_or(Err(SlskError::Disconnected)));
                }
                _ = tick.tick() => {}
            }
            let Some((stage, receiving_on)) = lock(&self.browses)
                .get(user)
                .map(|browse| (browse.stage, browse.receiving_on))
            else {
                return Waited::Closed;
            };
            if stage == BrowseStage::Reading {
                since = Instant::now();
                continue;
            }
            // The list may come over another of the peer's connections than the one that asked
            let carrier = receiving_on.unwrap_or(link.id);
            if !lock(&self.peers).is_link_open(user, carrier) {
                return Waited::Closed;
            }
            if let BrowseStage::Receiving { received, .. } = stage {
                if received != progress {
                    progress = received;
                    since = Instant::now();
                }
            }
            if since.elapsed() > limit {
                return Waited::Stalled;
            }
        }
    }

    fn set_browse_stage(&self, user: &str, stage: BrowseStage) {
        if let Some(browse) = lock(&self.browses).get_mut(user) {
            browse.stage = stage;
            browse.receiving_on = None;
        }
    }

    pub fn note_list_progress(&self, user: &str, link: u64, received: usize, total: usize) {
        if let Some(browse) = lock(&self.browses).get_mut(user) {
            if browse.stage == BrowseStage::Reading {
                return;
            }
            browse.receiving_on = Some(link);
            browse.stage = BrowseStage::Receiving {
                received: received.min(total) as u64,
                total: total as u64,
            };
        }
    }

    fn take_list(&self, user: &str) -> Option<oneshot::Sender<ListReply>> {
        let mut browses = lock(&self.browses);
        let browse = browses.get_mut(user)?;
        let list = browse.list.take()?;
        browse.stage = BrowseStage::Reading;
        browse.receiving_on = None;
        Some(list)
    }

    pub fn refuse_share_list(&self, user: &str) {
        if let Some(list) = self.take_list(user) {
            let _ = list.send(Err(SlskError::ShareListTooLarge));
        }
    }

    pub fn on_shared_list(self: &Arc<Self>, user: &str, frame: Vec<u8>) {
        let Some(list) = self.take_list(user) else {
            return;
        };
        let permits = self.parse_permits.clone();
        let user = user.to_string();
        self.spawn(async move {
            let Ok(permit) = permits.acquire_owned().await else {
                return;
            };
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let reply = parse_shared_list(&frame[8..]);
                if let Err(error) = &reply {
                    tracing::debug!("[slsk] unreadable share list from {user}: {error}");
                }
                let _ = list.send(reply);
            });
        });
    }

    pub async fn on_folder_response(self: &Arc<Self>, user: &str, frame: Vec<u8>) {
        if !self.folders.is_waiting(|(owner, _)| owner == user) {
            return;
        }
        let Ok(permit) = self.parse_permits.clone().acquire_owned().await else {
            return;
        };
        let inner = self.clone();
        let user = user.to_string();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if let Ok((token, _, dirs)) = parse_folder_contents(&frame[8..]) {
                inner.folders.answer(&(user, token), dirs);
            }
        });
    }
}
