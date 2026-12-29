use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde::{Deserialize, Serialize};

use super::{is_false, DownloadTask, TaskStatus};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskFileStamp {
    pub path: Vec<String>,
    pub length: u64,
    pub modified_secs: u64,
    pub modified_nanos: u32,
}

impl TaskFileStamp {
    pub fn from_stamps(stamps: &[risuko_bt::create::FileStamp]) -> Vec<Self> {
        stamps
            .iter()
            .map(Self::from_stamp)
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default()
    }

    fn from_stamp(stamp: &risuko_bt::create::FileStamp) -> Option<Self> {
        let since = stamp.modified.duration_since(std::time::UNIX_EPOCH).ok()?;
        Some(Self {
            path: stamp.path.clone(),
            length: stamp.length,
            modified_secs: since.as_secs(),
            modified_nanos: since.subsec_nanos(),
        })
    }

    fn to_stamp(&self) -> Option<risuko_bt::create::FileStamp> {
        if self.modified_nanos >= 1_000_000_000 {
            return None;
        }
        let modified = std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(
            self.modified_secs,
            self.modified_nanos,
        ))?;
        Some(risuko_bt::create::FileStamp {
            path: self.path.clone(),
            length: self.length,
            modified,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskResumeRecord {
    pub pieces: String,
    pub disk_state: String,
}

impl TaskResumeRecord {
    pub fn from_record(record: &risuko_bt::ResumeRecord) -> Self {
        Self {
            pieces: BASE64.encode(&record.pieces),
            disk_state: hex::encode(record.disk_state),
        }
    }

    fn to_record(&self) -> Option<risuko_bt::ResumeRecord> {
        let mut disk_state = [0; 32];
        hex::decode_to_slice(&self.disk_state, &mut disk_state).ok()?;
        Some(risuko_bt::ResumeRecord {
            pieces: BASE64.decode(&self.pieces).ok()?,
            disk_state,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeforeCheck {
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "is_false")]
    pub seeding: bool,
}

impl BeforeCheck {
    pub(crate) fn was_finished(self) -> bool {
        self.seeding || self.status == TaskStatus::Complete
    }
}

impl DownloadTask {
    pub(crate) fn verified_files(&self) -> Vec<risuko_bt::create::FileStamp> {
        self.bt_file_stamps
            .iter()
            .map(TaskFileStamp::to_stamp)
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default()
    }

    pub fn known_files(&self) -> risuko_bt::KnownFiles {
        let stamps = self.verified_files();
        if !stamps.is_empty() {
            return risuko_bt::KnownFiles::Complete(stamps);
        }
        self.bt_resume
            .as_ref()
            .and_then(TaskResumeRecord::to_record)
            .map_or_else(Default::default, risuko_bt::KnownFiles::Resumed)
    }

    pub(crate) fn forget_known_files(&mut self) {
        self.bt_file_stamps.clear();
        self.bt_resume = None;
    }

    pub fn has_initialized_bt_files(&self) -> bool {
        self.bt_files_initialized
            || !self.bt_initialized_files.is_empty()
            || self.completed_length > 0
            || !self.bt_file_stamps.is_empty()
    }

    pub(crate) fn has_new_initialized_bt_files(&self, owned: &[usize]) -> bool {
        !owned.is_empty()
            && (!self.bt_files_initialized
                || owned
                    .iter()
                    .any(|idx| !self.bt_initialized_files.contains(idx)))
    }

    pub(crate) fn record_initialized_bt_files(&mut self, owned: &[usize]) -> bool {
        if owned.is_empty() {
            return false;
        }
        let mut changed = !self.bt_files_initialized;
        if self.bt_initialized_files != owned {
            let prev_len = self.bt_initialized_files.len();
            self.bt_initialized_files.extend_from_slice(owned);
            self.bt_initialized_files.sort_unstable();
            self.bt_initialized_files.dedup();
            changed |= self.bt_initialized_files.len() != prev_len;
        }
        self.bt_files_initialized = true;
        changed
    }

    pub(crate) fn needs_path_check(&self) -> bool {
        self.bt_paths_unchecked || !self.has_initialized_bt_files()
    }

    pub(crate) fn rechecks_finished_files(&self) -> bool {
        self.bt_recheck.is_some_and(BeforeCheck::was_finished)
    }

    // A check that is resumed by hand no longer ends in a pause
    pub(crate) fn resume_check(&mut self) {
        if let Some(before) = self.bt_recheck.as_mut() {
            if before.status != TaskStatus::Complete {
                before.status = TaskStatus::Active;
            }
        }
    }
}
