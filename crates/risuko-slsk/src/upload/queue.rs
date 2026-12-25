use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::links::PeerLink;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadState {
    Queued(u32),
    Active,
}

#[derive(Debug, Clone)]
pub struct UploadInfo {
    pub username: String,
    pub path: String,
    pub size: u64,
    pub sent: u64,
    pub speed: u64,
    pub state: UploadState,
}

pub(super) struct Upload {
    pub user: String,
    pub path: String,
    pub real: PathBuf,
    pub link: PeerLink,
    pub size: AtomicU64,
    pub sent: AtomicU64,
    pub speed: AtomicU64,
    pub cancel: CancellationToken,
}

impl Upload {
    pub fn is(&self, user: &str, path: &str) -> bool {
        self.user == user && self.path == path
    }

    pub fn info(&self, state: UploadState) -> UploadInfo {
        UploadInfo {
            username: self.user.clone(),
            path: self.path.clone(),
            size: self.size.load(Ordering::Relaxed),
            sent: self.sent.load(Ordering::Relaxed),
            speed: self.speed.load(Ordering::Relaxed),
            state,
        }
    }
}

#[derive(Default)]
pub(crate) struct Uploads {
    pub(super) queue: VecDeque<Arc<Upload>>,
    pub(super) active: Vec<Arc<Upload>>,
}

impl Uploads {
    pub fn counts(&self) -> (usize, usize) {
        (self.queue.len(), self.active.len())
    }

    pub fn has_active(&self, user: &str) -> bool {
        self.active.iter().any(|upload| upload.user == user)
    }

    // The user with the fewest running uploads goes first, then whoever asked first
    pub(super) fn start_next(&mut self, slots: usize) -> Option<Arc<Upload>> {
        if self.active.len() >= slots {
            return None;
        }
        let running = |user: &str| self.active.iter().filter(|it| it.user == user).count();
        let index = self
            .queue
            .iter()
            .enumerate()
            .min_by_key(|(position, upload)| (running(&upload.user), *position))
            .map(|(position, _)| position)?;
        let upload = self.queue.remove(index)?;
        self.active.push(upload.clone());
        Some(upload)
    }
}
