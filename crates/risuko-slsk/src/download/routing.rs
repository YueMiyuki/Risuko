use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use risuko_http::BoxedIo;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tokio::time::timeout;

use crate::error::SlskError;
use crate::links::PeerLink;
use crate::requests::{CODE_TRANSFER_RESPONSE, CODE_UPLOAD_DENIED};
use crate::session::Inner;
use crate::waiters::lock;
use crate::wire::{Reader, Writer};

const FILE_TOKEN_TIMEOUT: Duration = Duration::from_secs(15);

pub(super) enum DlEvent {
    Place(u32),
    Granted { token: u32, size: u64 },
    File { token: u32, stream: BoxedIo },
    Denied(String),
    Failed,
    LinkLost,
}

pub(super) type Key = (String, String);

#[derive(Default)]
pub(crate) struct Downloads {
    slots: HashMap<Key, mpsc::Sender<DlEvent>>,
    // Which download each transfer token of an uploader belongs to
    tokens: HashMap<(String, u32), String>,
}

impl Downloads {
    // False when the file is being downloaded already
    pub(super) fn add(&mut self, key: Key, events: mpsc::Sender<DlEvent>) -> bool {
        match self.slots.entry(key) {
            std::collections::hash_map::Entry::Occupied(_) => false,
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(events);
                true
            }
        }
    }

    pub fn has_user(&self, user: &str) -> bool {
        self.slots.keys().any(|(owner, _)| owner == user)
    }

    pub fn link_lost(&self, user: &str) {
        for ((owner, _), slot) in &self.slots {
            if owner == user {
                let _ = slot.try_send(DlEvent::LinkLost);
            }
        }
    }

    // Some clients change the case of the path they were asked for
    fn find(&self, user: &str, path: &str) -> Option<(&Key, &mpsc::Sender<DlEvent>)> {
        self.slots
            .get_key_value(&(user.to_string(), path.to_string()))
            .or_else(|| {
                self.slots
                    .iter()
                    .find(|((owner, it), _)| owner == user && it.eq_ignore_ascii_case(path))
            })
    }

    fn send(&self, user: &str, path: &str, event: DlEvent) {
        if let Some((_, slot)) = self.find(user, path) {
            let _ = slot.try_send(event);
        }
    }

    fn grant(&mut self, user: &str, path: &str, token: u32, size: u64) -> bool {
        let Some(((owner, path), slot)) = self.find(user, path) else {
            return false;
        };
        let (owner, path, slot) = (owner.clone(), path.clone(), slot.clone());
        self.forget_tokens(&owner, &path);
        self.tokens.insert((owner, token), path);
        let _ = slot.try_send(DlEvent::Granted { token, size });
        true
    }

    fn forget_tokens(&mut self, user: &str, path: &str) {
        self.tokens
            .retain(|(owner, _), it| owner != user || it != path);
    }
}

pub(super) struct Slot<'a> {
    pub inner: &'a Inner,
    pub key: Key,
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut downloads = lock(&self.inner.downloads);
        downloads.slots.remove(&self.key);
        downloads.forget_tokens(&self.key.0, &self.key.1);
    }
}

impl Inner {
    pub fn on_transfer_request(
        self: &Arc<Self>,
        user: &str,
        link: &PeerLink,
        reader: &mut Reader<'_>,
    ) -> Result<(), SlskError> {
        let direction = reader.u32()?;
        let token = reader.u32()?;
        let path = reader.str()?;
        let reply = Writer::new().u32(token);
        let reply = match direction {
            // An older way of asking to download from us
            0 => {
                let queued = self.enqueue_upload(user, link, &path);
                reply.bool(false).str(queued.err().unwrap_or("Queued"))
            }
            1 => {
                let size = reader.u64()?;
                if !lock(&self.peers).matches_verified(user, link.remote_ip) {
                    return Ok(());
                }
                if lock(&self.downloads).grant(user, &path, token, size) {
                    reply.bool(true)
                } else {
                    reply.bool(false).str("Cancelled")
                }
            }
            _ => return Ok(()),
        };
        link.send(reply.frame32(CODE_TRANSFER_RESPONSE));
        Ok(())
    }

    fn download_event(&self, user: &str, link: &PeerLink, path: &str, event: DlEvent) {
        if lock(&self.peers).matches_verified(user, link.remote_ip) {
            lock(&self.downloads).send(user, path, event);
        }
    }

    pub fn on_download_place(&self, user: &str, link: &PeerLink, path: &str, place: u32) {
        self.download_event(user, link, path, DlEvent::Place(place));
    }

    pub fn on_upload_failed(&self, user: &str, link: &PeerLink, path: &str) {
        self.download_event(user, link, path, DlEvent::Failed);
    }

    pub fn on_upload_denied(&self, user: &str, link: &PeerLink, path: &str, reason: String) {
        self.download_event(user, link, path, DlEvent::Denied(reason));
    }

    pub fn on_queue_upload(&self, user: &str, link: &PeerLink, path: &str) {
        if let Err(reason) = self.enqueue_upload(user, link, path) {
            let denial = Writer::new().str(path).str(reason);
            link.send(denial.frame32(CODE_UPLOAD_DENIED));
        }
    }

    pub async fn on_file_stream(
        self: Arc<Self>,
        user: String,
        remote_ip: Option<IpAddr>,
        mut stream: BoxedIo,
    ) {
        let mut token = [0u8; 4];
        let read = timeout(FILE_TOKEN_TIMEOUT, stream.read_exact(&mut token)).await;
        if !matches!(read, Ok(Ok(_))) {
            return;
        }
        let token = u32::from_le_bytes(token);
        if !lock(&self.peers).matches_verified(&user, remote_ip) {
            return;
        }
        let mut downloads = lock(&self.downloads);
        if let Some(path) = downloads.tokens.remove(&(user.clone(), token)) {
            downloads.send(&user, &path, DlEvent::File { token, stream });
        }
    }
}
