use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use risuko_engine::engine::{self, ed2k::kad::KadState, options::EngineOptions};
use serde::Serialize;
use serde_json::{json, Map, Value};

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const PROXY_PROBE_URL: &str = "https://www.cloudflare.com/cdn-cgi/trace";
const PROXY_PROBE_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum HealthStatus {
    Ok,
    Warn,
    Fail,
    Skipped,
}

impl HealthStatus {
    fn rank(self) -> u8 {
        match self {
            Self::Ok => 0,
            Self::Skipped => 1,
            Self::Warn => 2,
            Self::Fail => 3,
        }
    }

    fn worst(self, other: Self) -> Self {
        if self.rank() >= other.rank() {
            self
        } else {
            other
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthFix {
    pub kind: &'static str,
    pub target: Option<String>,
}

impl HealthFix {
    fn open_pref(target: &'static str) -> Self {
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
    fn new(id: &str, status: HealthStatus, msg: impl Into<String>, fix: Option<HealthFix>) -> Self {
        Self {
            id: id.to_string(),
            status,
            message: msg.into(),
            fix,
            details: None,
        }
    }
    fn ok(id: &str, msg: impl Into<String>) -> Self {
        Self::new(id, HealthStatus::Ok, msg, None)
    }
    fn warn(id: &str, msg: impl Into<String>, fix: Option<HealthFix>) -> Self {
        Self::new(id, HealthStatus::Warn, msg, fix)
    }
    fn fail(id: &str, msg: impl Into<String>, fix: Option<HealthFix>) -> Self {
        Self::new(id, HealthStatus::Fail, msg, fix)
    }
    fn skipped(id: &str, msg: impl Into<String>) -> Self {
        Self::new(id, HealthStatus::Skipped, msg, None)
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

impl HealthCategory {
    fn from_checks(id: &'static str, checks: Vec<HealthCheck>) -> Self {
        let status = checks
            .iter()
            .map(|c| c.status)
            .fold(HealthStatus::Ok, HealthStatus::worst);
        Self { id, status, checks }
    }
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

pub async fn run_health_checks(
    system_cfg: &Map<String, Value>,
    user_cfg: &Map<String, Value>,
    log_dir: &Path,
    categories: Option<&[String]>,
    slow_probes: bool,
    platform: HealthPlatformContext,
) -> HealthReport {
    let options = EngineOptions::from_config(system_cfg, user_cfg);
    let engine_running = engine::engine_uptime().is_some();
    let want = |id: &str| {
        categories
            .map(|list| list.iter().any(|c| c == id))
            .unwrap_or(true)
    };

    let (bt_snap, tracker_urls, kad_snap) = match engine::get_manager().await {
        Some(mgr) if want("bittorrent") || want("network") => {
            let bt = mgr.bt_health_snapshot().await;
            let urls = if want("bittorrent") {
                mgr.list_active_tracker_urls().await
            } else {
                Vec::new()
            };
            let kad = if want("network") {
                Some(mgr.kad_health_snapshot().await)
            } else {
                None
            };
            (bt, urls, kad)
        }
        _ => (None, Vec::new(), None),
    };

    let mut cats = Vec::new();
    if want("general") {
        let mut checks = Vec::new();
        checks.push(if engine_running {
            let uptime_s = engine::engine_uptime().map(|d| d.as_secs()).unwrap_or(0);
            HealthCheck::ok("engine-status", format!("Running ({uptime_s}s uptime)"))
                .with_details(json!({ "version": APP_VERSION, "uptimeSecs": uptime_s }))
        } else {
            HealthCheck::fail(
                "engine-status",
                "Engine is not running",
                Some(HealthFix::restart_engine()),
            )
        });
        let rpc_port = options.get_str("rpc-listen-port").unwrap_or("16800");
        let rpc_host = options.get_str("rpc-host").unwrap_or("127.0.0.1");
        checks.push(HealthCheck::ok(
            "rpc-endpoint",
            format!("{rpc_host}:{rpc_port}"),
        ));
        cats.push(HealthCategory::from_checks("general", checks));
    }

    if want("network") {
        let mut checks = Vec::new();
        let proxy = options.get_str("all-proxy").unwrap_or("").trim();
        let sanitized_proxy = crate::cloud_sync::strip_proxy_credentials(proxy);
        if proxy.is_empty() {
            checks.push(HealthCheck::ok(
                "http-proxy",
                "Direct connection (no proxy)",
            ));
        } else if slow_probes {
            match probe_http(Some(proxy)).await {
                Ok(ms) => checks.push(HealthCheck::ok(
                    "http-proxy",
                    format!("Proxy reachable ({ms}ms)"),
                )),
                Err(e) => {
                    let msg = e.replace(proxy, &sanitized_proxy);
                    checks.push(HealthCheck::fail(
                        "http-proxy",
                        format!("Proxy unreachable: {msg}"),
                        Some(HealthFix::open_pref("proxy")),
                    ));
                }
            }
        } else {
            checks.push(HealthCheck::ok(
                "http-proxy",
                format!("Configured ({sanitized_proxy})"),
            ));
        }

        if slow_probes {
            match probe_http(None).await {
                Ok(ms) => checks.push(HealthCheck::ok("internet", format!("Reachable ({ms}ms)"))),
                Err(e) => checks.push(HealthCheck::warn(
                    "internet",
                    format!("Probe failed: {e}"),
                    None,
                )),
            }
        } else {
            checks.push(HealthCheck::skipped(
                "internet",
                "Run Full Check to probe connectivity",
            ));
        }

        if let Some(kad) = kad_snap {
            let (st, msg) = match kad.state {
                KadState::Ready | KadState::Searching => (
                    HealthStatus::Ok,
                    format!("Kad ready ({} contacts)", kad.routing_contacts),
                ),
                KadState::Bootstrapping => (HealthStatus::Warn, "Kad bootstrapping".to_string()),
                KadState::Disabled | KadState::Stopped => {
                    (HealthStatus::Skipped, "Kad disabled".to_string())
                }
                KadState::Timeout | KadState::Error => {
                    (HealthStatus::Warn, "Kad failed or timed out".to_string())
                }
            };
            checks.push(HealthCheck::new("kad", st, msg, None));
        }
        cats.push(HealthCategory::from_checks("network", checks));
    }

    if want("bittorrent") {
        let mut checks = Vec::new();
        if let Some(bt) = bt_snap {
            checks.push(
                HealthCheck::ok(
                    "bt-listen",
                    format!("Port {} (DHT {} nodes)", bt.listen_port, bt.dht_nodes),
                )
                .with_details(json!({
                    "listenPort": bt.listen_port,
                    "dhtNodes": bt.dht_nodes,
                })),
            );
        } else {
            checks.push(HealthCheck::skipped("bt-listen", "BitTorrent inactive"));
        }
        checks.push(HealthCheck::ok(
            "bt-trackers",
            format!("{} active tracker URL(s)", tracker_urls.len()),
        ));
        cats.push(HealthCategory::from_checks("bittorrent", checks));
    }

    if want("disk") {
        let dir = options.get_str("dir").unwrap_or("").trim();
        let mut checks = Vec::new();
        if dir.is_empty() {
            checks.push(HealthCheck::warn(
                "download-dir",
                "Download directory not configured",
                Some(HealthFix::open_pref("dir")),
            ));
        } else {
            let dir_owned = dir.to_string();
            let probe = tokio::task::spawn_blocking(move || {
                let p = Path::new(&dir_owned);
                if !p.exists() {
                    Ok(None)
                } else {
                    fs4::available_space(p).map(Some).map_err(|e| e.to_string())
                }
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r);
            match probe {
                Ok(None) => {
                    checks.push(HealthCheck::fail(
                        "download-dir",
                        format!("Directory missing: {dir}"),
                        Some(HealthFix::open_pref("dir")),
                    ));
                }
                Ok(Some(avail)) => {
                    let gib = avail as f64 / (1024.0 * 1024.0 * 1024.0);
                    let check = if avail < 2 * 1024 * 1024 * 1024 {
                        HealthCheck::warn(
                            "download-dir",
                            format!("Low disk space ({gib:.2} GiB free) at {dir}"),
                            Some(HealthFix::open_pref("dir")),
                        )
                    } else {
                        HealthCheck::ok("download-dir", format!("{gib:.1} GiB available at {dir}"))
                    };
                    checks.push(check);
                }
                Err(e) => checks.push(HealthCheck::warn(
                    "download-dir",
                    format!("Could not query free space: {e}"),
                    None,
                )),
            }
        }
        cats.push(HealthCategory::from_checks("disk", checks));
    }

    if want("system") {
        let mut checks = Vec::new();
        checks.push(HealthCheck::ok(
            "vault",
            if platform.vault_enabled {
                "OS keychain active"
            } else {
                "File fallback (OS keychain unavailable)"
            },
        ));
        if let Some(auto) = platform.autostart_enabled {
            checks.push(HealthCheck::ok(
                "autostart",
                if auto { "Enabled" } else { "Disabled" },
            ));
        }
        checks.push(HealthCheck::ok(
            "sleep-inhibit",
            if platform.sleep_inhibit_active {
                "Active (preventing sleep)"
            } else {
                "Idle"
            },
        ));
        cats.push(HealthCategory::from_checks("system", checks));
    }

    if want("config") {
        let mut checks = Vec::new();
        let rpc_secret = options.get_str("rpc-secret").unwrap_or("").trim();
        checks.push(if rpc_secret.is_empty() {
            HealthCheck::warn(
                "rpc-secret",
                "RPC secret is empty",
                Some(HealthFix::open_pref("rpc-listen-port")),
            )
        } else {
            HealthCheck::ok("rpc-secret", "RPC secret configured")
        });
        let allow_any = options.get_bool("rpc-allow-any-dir").unwrap_or(false);
        checks.push(if allow_any {
            HealthCheck::warn(
                "rpc-path-confinement",
                "RPC clients can write to any local path",
                Some(HealthFix::open_pref("rpc-allow-any-dir")),
            )
        } else {
            HealthCheck::ok("rpc-path-confinement", "RPC confined to download folders")
        });
        cats.push(HealthCategory::from_checks("config", checks));
    }

    if want("logs") {
        let mut checks = Vec::new();
        let log_dir_owned = log_dir.to_path_buf();
        let listed =
            tokio::task::spawn_blocking(move || crate::logging::list_log_files(&log_dir_owned))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r);
        match listed {
            Ok(files) => {
                let total_bytes: u64 = files.iter().map(|f| f.size).sum();
                checks.push(
                    HealthCheck::ok(
                        "log-files",
                        format!(
                            "{} file(s), {}",
                            files.len(),
                            crate::utils::format::bytes_to_size(total_bytes)
                        ),
                    )
                    .with_details(json!({ "dir": log_dir.to_string_lossy() })),
                );
            }
            Err(e) => checks.push(HealthCheck::warn(
                "log-files",
                format!("Could not list logs: {e}"),
                Some(HealthFix::open_log_dir()),
            )),
        }
        cats.push(HealthCategory::from_checks("logs", checks));
    }

    #[cfg(not(target_os = "android"))]
    if want("tools") {
        let found_tools = tokio::task::spawn_blocking(|| {
            ["yt-dlp", "ffmpeg"]
                .into_iter()
                .map(|tool| (tool, which_tool(tool)))
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        let mut checks = Vec::new();
        for (tool, found) in found_tools {
            checks.push(if let Some(p) = found {
                HealthCheck::ok(tool, format!("Available ({p})"))
            } else {
                HealthCheck::skipped(tool, "Not installed on PATH (optional for media/M3U8)")
            });
        }
        cats.push(HealthCategory::from_checks("tools", checks));
    }

    let overall_status = cats
        .iter()
        .map(|c| c.status)
        .fold(HealthStatus::Ok, HealthStatus::worst);

    let generated_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;

    HealthReport {
        generated_at_ms,
        engine_running,
        overall_status,
        categories: cats,
        log_path: log_dir.to_string_lossy().into_owned(),
    }
}

async fn probe_http(proxy: Option<&str>) -> Result<u128, String> {
    let start = std::time::Instant::now();
    let mut builder = risuko_http::Client::builder().timeout(PROXY_PROBE_TIMEOUT);
    if let Some(p) = proxy {
        let parsed = risuko_http::Proxy::all(p).map_err(|e| e.to_string())?;
        builder = builder.proxy(parsed);
    }
    let client = builder.build().map_err(|e| e.to_string())?;
    let resp = client
        .get(PROXY_PROBE_URL)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    Ok(start.elapsed().as_millis())
}

#[cfg(not(target_os = "android"))]
fn which_tool(name: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = if cfg!(windows) {
            dir.join(format!("{name}.exe"))
        } else {
            dir.join(name)
        };
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn redacts_proxy_credentials_from_health_report() {
        let mut sys = Map::new();
        sys.insert(
            "all-proxy".into(),
            json!("http://alice:supersecret@proxy.example:8080"),
        );
        let dir = tempfile::tempdir().unwrap();
        let report = run_health_checks(
            &sys,
            &Map::new(),
            dir.path(),
            Some(&["network".to_string()]),
            false,
            HealthPlatformContext::default(),
        )
        .await;
        let serialized = serde_json::to_string(&report).unwrap();
        assert!(!serialized.contains("supersecret"));
        assert!(!serialized.contains("alice"));
        assert!(serialized.contains("http://proxy.example:8080"));
    }
}
