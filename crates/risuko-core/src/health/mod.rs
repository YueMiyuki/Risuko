mod app;
mod bittorrent;
mod disk;
mod kad;
mod logs;
mod network;
#[cfg(not(target_os = "android"))]
mod tools;
mod trackers;

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use risuko_engine::engine::ed2k::kad::KadHealthSnapshot;
use risuko_engine::engine::options::{json_bool, EngineOptions};
use risuko_engine::engine::{self, torrent::BtHealthSnapshot};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::i18n::I18n;
use crate::settings::{Kind, Setting};

const ENGINE_LIMIT: Duration = Duration::from_secs(5);

// A group shows its highest, so something switched off hides nothing
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum HealthStatus {
    Skipped,
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthFix {
    pub kind: &'static str,
    pub target: Option<String>,
}

impl HealthFix {
    fn open_pref(target: &str) -> Self {
        Self {
            kind: "open-preference",
            target: Some(target.to_string()),
        }
    }

    fn restart_engine() -> Self {
        Self {
            kind: "restart-engine",
            target: None,
        }
    }

    fn open_log_dir() -> Self {
        Self {
            kind: "open-log-dir",
            target: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCheck {
    pub id: String,
    pub status: HealthStatus,
    pub message: String,
    pub fix: Option<HealthFix>,
    pub details: Option<Value>,
}

impl HealthCheck {
    fn new(
        id: &str,
        status: HealthStatus,
        message: impl Into<String>,
        fix: Option<HealthFix>,
    ) -> Self {
        Self {
            id: id.to_string(),
            status,
            message: message.into(),
            fix,
            details: None,
        }
    }

    fn ok(id: &str, message: impl Into<String>) -> Self {
        Self::new(id, HealthStatus::Ok, message, None)
    }

    fn warn(id: &str, message: impl Into<String>, fix: Option<HealthFix>) -> Self {
        Self::new(id, HealthStatus::Warn, message, fix)
    }

    fn fail(id: &str, message: impl Into<String>, fix: Option<HealthFix>) -> Self {
        Self::new(id, HealthStatus::Fail, message, fix)
    }

    fn skipped(id: &str, message: impl Into<String>) -> Self {
        Self::new(id, HealthStatus::Skipped, message, None)
    }

    fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCategory {
    pub id: &'static str,
    pub status: HealthStatus,
    pub checks: Vec<HealthCheck>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthReport {
    pub generated_at_ms: u64,
    pub engine_running: bool,
    pub overall_status: HealthStatus,
    pub categories: Vec<HealthCategory>,
    pub log_path: String,
}

#[derive(Debug, Clone, Default)]
pub struct HealthPlatformContext {
    pub autostart_enabled: Option<bool>,
    pub sleep_inhibit_active: bool,
    pub vault_enabled: bool,
}

// A setting in the words of the settings page
fn setting_line(key: &str, value: &str, t: &I18n) -> String {
    let setting = Setting::find(key);
    let options = match setting.map(|setting| setting.kind) {
        Some(Kind::Choice { options }) => options,
        _ => &[],
    };
    let option = options.iter().find(|(stored, _)| *stored == value);
    let name = t.t(setting.map_or(key, |setting| setting.label));
    let value = t.t(option.map_or(value, |(_, label)| label));
    t.t_args(
        "health.results.setting",
        &[("name", &name), ("value", &value)],
    )
}

fn worst(statuses: impl Iterator<Item = HealthStatus>) -> HealthStatus {
    statuses.max().unwrap_or(HealthStatus::Ok)
}

// A look at a dead mount never ends, so no other may start while one still waits
static UNANSWERED: Mutex<BTreeMap<PathBuf, Weak<()>>> = Mutex::new(BTreeMap::new());

// None when the file system does not answer in time
async fn look<T: Send + 'static>(
    path: &Path,
    limit: Duration,
    work: impl FnOnce(&Path) -> T + Send + 'static,
) -> Option<T> {
    let waiting = |look: &Weak<()>| look.strong_count() > 0;
    if UNANSWERED.lock().ok()?.get(path).is_some_and(waiting) {
        return None;
    }
    let look = Arc::new(());
    let seen = Arc::downgrade(&look);
    let place = path.to_path_buf();
    let work = tokio::task::spawn_blocking(move || {
        let _look = look;
        work(&place)
    });
    if let Ok(answer) = tokio::time::timeout(limit, work).await {
        return answer.ok();
    }
    let mut unanswered = UNANSWERED.lock().ok()?;
    unanswered.retain(|_, look| waiting(look));
    unanswered.insert(path.to_path_buf(), seen);
    None
}

#[derive(Default)]
struct EngineSnapshot {
    bt: Option<BtHealthSnapshot>,
    tracker_urls: Vec<String>,
    kad: Option<KadHealthSnapshot>,
}

async fn engine_snapshot() -> EngineSnapshot {
    let read = async {
        let Some(manager) = engine::get_manager().await else {
            return EngineSnapshot::default();
        };
        EngineSnapshot {
            bt: manager.bt_health_snapshot().await,
            tracker_urls: manager.list_active_tracker_urls().await,
            kad: Some(manager.kad_health_snapshot().await),
        }
    };
    tokio::time::timeout(ENGINE_LIMIT, read)
        .await
        .unwrap_or_default()
}

pub async fn run_health_checks(
    system_cfg: &Map<String, Value>,
    user_cfg: &Map<String, Value>,
    log_dir: &Path,
    categories: Option<&[String]>,
    slow_probes: bool,
    platform: HealthPlatformContext,
) -> HealthReport {
    let options = EngineOptions::from_config(system_cfg, user_cfg);
    let locale = user_cfg.get("locale").and_then(Value::as_str);
    let t = &I18n::new(locale.unwrap_or("auto"));
    let engine_running = engine::engine_uptime().is_some();
    let is_wanted = |id: &str| categories.is_none_or(|list| list.iter().any(|c| c == id));
    let snapshot = if is_wanted("bittorrent") || is_wanted("network") {
        engine_snapshot().await
    } else {
        EngineSnapshot::default()
    };

    async fn category(
        id: &'static str,
        is_wanted: bool,
        checks: impl Future<Output = Vec<HealthCheck>>,
    ) -> Option<HealthCategory> {
        if !is_wanted {
            return None;
        }
        let checks = checks.await;
        let status = worst(checks.iter().map(|check| check.status));
        Some(HealthCategory { id, status, checks })
    }

    let general = category("general", is_wanted("general"), async {
        let live = engine_running.then(engine::startup_snapshot).flatten();
        app::general(&options, live.as_ref(), engine_running, t)
    });
    let network = category("network", is_wanted("network"), async {
        network::checks(&options, user_cfg.get("proxy"), slow_probes, &snapshot, t).await
    });
    let bittorrent = category("bittorrent", is_wanted("bittorrent"), async {
        bittorrent::checks(&options, &snapshot, slow_probes, t).await
    });
    let disk = category(
        "disk",
        is_wanted("disk"),
        disk::checks(&options, user_cfg, t),
    );
    let system = category("system", is_wanted("system"), async {
        let prevent_sleep = user_cfg.get("prevent-sleep-while-downloading");
        app::system(
            &platform,
            prevent_sleep.and_then(json_bool).unwrap_or(true),
            t,
        )
    });
    let config = category("config", is_wanted("config"), async {
        let started_with = engine::startup_snapshot();
        app::config(system_cfg, user_cfg, &options, started_with.as_ref(), t)
    });
    let logs = category("logs", is_wanted("logs"), logs::checks(log_dir, t));
    #[cfg(not(target_os = "android"))]
    let tools = category("tools", is_wanted("tools"), tools::checks(t));
    #[cfg(target_os = "android")]
    let tools = std::future::ready(None::<HealthCategory>);

    let (general, network, bittorrent, disk, system, config, logs, tools) =
        tokio::join!(general, network, bittorrent, disk, system, config, logs, tools);
    let categories: Vec<HealthCategory> = [
        general, network, bittorrent, disk, system, config, logs, tools,
    ]
    .into_iter()
    .flatten()
    .collect();

    HealthReport {
        generated_at_ms: risuko_util::now_ms(),
        engine_running,
        overall_status: worst(categories.iter().map(|category| category.status)),
        categories,
        log_path: log_dir.to_string_lossy().into_owned(),
    }
}

#[cfg(test)]
mod tests;
