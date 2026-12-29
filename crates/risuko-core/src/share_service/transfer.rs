use risuko_share::{FileMeta, PathKind, ShareEvent};
use serde::{Deserialize, Serialize};

const SPEED_SAMPLE_MS: u64 = 250;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShareDirection {
    Send,
    Receive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShareStatus {
    Preparing,
    Waiting,
    Connecting,
    Transferring,
    Completed,
    Terminated,
    Error,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareTransfer {
    pub id: String,
    pub direction: ShareDirection,
    pub status: ShareStatus,
    pub file_count: usize,
    pub first_file: Option<String>,
    pub device_code: Option<String>,
    pub url: Option<String>,
    pub share_id: Option<String>,
    pub path: String,
    pub transferred: u64,
    pub total: u64,
    pub speed_bps: f64,
    pub error: Option<String>,
    pub dest_dir: Option<String>,
    pub created_at: u64,
}

fn path_label(path: PathKind) -> &'static str {
    match path {
        PathKind::Direct => "direct",
        PathKind::Relay => "relay",
        PathKind::Mixed => "mixed",
        PathKind::Unknown => "unknown",
    }
}

impl ShareTransfer {
    pub(super) fn new(direction: ShareDirection, status: ShareStatus) -> Self {
        Self {
            id: risuko_util::format_uuid_v4(rand::random()),
            direction,
            status,
            file_count: 0,
            first_file: None,
            device_code: None,
            url: None,
            share_id: None,
            path: path_label(PathKind::Unknown).to_string(),
            transferred: 0,
            total: 0,
            speed_bps: 0.0,
            error: None,
            dest_dir: None,
            created_at: risuko_util::now_ms(),
        }
    }

    pub(super) fn set_files(&mut self, files: &[FileMeta], total: u64) {
        self.file_count = files.len();
        self.first_file = files.first().map(|file| file.name.clone());
        self.total = total;
    }

    fn is_partial(&self) -> bool {
        self.total > 0 && self.transferred < self.total
    }
}

pub(super) struct Entry {
    pub transfer: ShareTransfer,
    // Time and byte count the speed was last worked out at
    pub sample: Option<(u64, u64)>,
}

impl Entry {
    pub(super) fn apply(&mut self, event: ShareEvent, now: u64) {
        let transfer = &mut self.transfer;
        if transfer.status == ShareStatus::Cancelled {
            return;
        }
        match event {
            ShareEvent::Connected => transfer.status = ShareStatus::Transferring,
            ShareEvent::Path { path } => transfer.path = path_label(path).to_string(),
            ShareEvent::Progress { transferred, total } => {
                transfer.status = ShareStatus::Transferring;
                transfer.transferred = transferred;
                if total > 0 {
                    transfer.total = total;
                }
                self.measure_speed(transferred, now);
            }
            ShareEvent::Completed if transfer.is_partial() => {
                transfer.status = ShareStatus::Terminated;
                self.sample = None;
            }
            ShareEvent::Completed => {
                transfer.status = ShareStatus::Completed;
                transfer.transferred = transfer.transferred.max(transfer.total);
                self.sample = None;
            }
            ShareEvent::Terminated => {
                transfer.status = ShareStatus::Terminated;
                self.sample = None;
            }
            ShareEvent::Error { message } => {
                let had_begun = transfer.transferred > 0 && transfer.is_partial();
                transfer.status = if had_begun {
                    ShareStatus::Terminated
                } else {
                    ShareStatus::Error
                };
                transfer.error = Some(message);
                self.sample = None;
            }
        }
    }

    // Progress arrives several times a second, so the speed is taken over longer stretches
    fn measure_speed(&mut self, bytes: u64, now: u64) {
        if let Some((at, before)) = self.sample {
            let elapsed = now.saturating_sub(at);
            if elapsed < SPEED_SAMPLE_MS {
                return;
            }
            let instant = bytes.saturating_sub(before) as f64 * 1000.0 / elapsed as f64;
            let speed = &mut self.transfer.speed_bps;
            *speed = if *speed > 0.0 {
                *speed * 0.6 + instant * 0.4
            } else {
                instant
            };
        }
        self.sample = Some((now, bytes));
    }
}
