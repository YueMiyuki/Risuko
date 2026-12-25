use std::sync::Arc;
use std::time::Duration;

use risuko_engine::engine;
use serde_json::{Map, Value};

use super::{lock, CoreEvent, Policies};

const COUNTDOWN_SECS: u32 = 60;
const SETTING: &str = "shutdown-when-complete";

impl Policies {
    pub fn cancel_shutdown(&self) {
        if let Some(countdown) = lock(&self.shutdown).take() {
            countdown.abort();
            self.tell(CoreEvent::ShutdownCountdown { seconds_left: None });
        }
    }

    async fn may_shut_down(&self) -> bool {
        if !self.is_on(SETTING, false) || self.pending_retries() > 0 || self.has_uploads().await {
            return false;
        }
        let Some(mgr) = engine::get_manager().await else {
            return true;
        };
        let counts = mgr.global_stat().await.counts;
        counts.active + counts.waiting + counts.scheduled == 0
    }

    pub(super) async fn offer_shutdown(self: &Arc<Self>) {
        if cfg!(target_os = "android") || !self.may_shut_down().await {
            return;
        }
        let mut countdown = lock(&self.shutdown);
        if countdown.is_none() {
            let this = self.clone();
            let counting = tokio::spawn(async move { this.count_down().await });
            *countdown = Some(counting.abort_handle());
        }
    }

    async fn count_down(&self) {
        for seconds_left in (1..=COUNTDOWN_SECS).rev() {
            if !self.may_shut_down().await {
                self.cancel_shutdown();
                return;
            }
            self.tell(CoreEvent::ShutdownCountdown {
                seconds_left: Some(seconds_left),
            });
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let is_time = self.may_shut_down().await;
        self.cancel_shutdown();
        if is_time {
            let off = Map::from_iter([(SETTING.to_string(), Value::Bool(false))]);
            let _ = lock(&self.config).set_user_config_map(&off);
            self.tell(CoreEvent::PreferencesChanged);
            self.tell(CoreEvent::ShutdownTriggered);
        }
    }
}
