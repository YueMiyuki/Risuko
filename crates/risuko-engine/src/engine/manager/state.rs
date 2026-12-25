use super::*;

impl DownloadTask {
    pub(super) fn halt(&mut self, status: TaskStatus, now_ms: u64) {
        self.status = status;
        self.download_speed = 0;
        self.upload_speed = 0;
        pause_seed_clock(self, now_ms);
    }

    // A torrent keeps running in the engine, everything else queues for a slot
    pub(super) fn run_again(&mut self) {
        if self.kind == TaskKind::Torrent {
            self.status = TaskStatus::Active;
            resume_seed_clock(self, crate::engine::util::now_ms());
            self.resume_check();
        } else {
            self.status = TaskStatus::Waiting;
        }
    }

    pub(super) fn clear_failure(&mut self) {
        self.error_code = None;
        self.error_message = None;
        self.usenet_repair_failure = None;
        self.usenet_warning = None;
    }

    pub(super) fn can_pause(&self) -> bool {
        matches!(self.status, TaskStatus::Active | TaskStatus::Waiting)
    }

    pub(super) fn can_resume(&self) -> bool {
        matches!(self.status, TaskStatus::Paused | TaskStatus::Error)
    }

    pub(super) fn can_be_edited(&self) -> bool {
        !self.status.is_stopped() || self.status == TaskStatus::Error
    }
}
