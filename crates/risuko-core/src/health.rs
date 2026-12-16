use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
#[cfg(not(target_os = "android"))]
use std::sync::Mutex;
use std::time::Duration;
#[cfg(not(target_os = "android"))]
use std::time::Instant;

#[cfg(not(target_os = "android"))]
use risuko_engine::engine::media;
use risuko_engine::engine::{
    self,
    ed2k::kad::{KadHealthSnapshot, KadState},
    options::{json_bool, EngineOptions},
    rpc::ALLOW_ORIGIN_ALL_KEY,
    torrent::BtHealthSnapshot,
};
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::logging::{is_valid_log_filename, scan_log_line};
use crate::utils::format::bytes_to_size;

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const PROXY_PROBE_URL: &str = "https://www.cloudflare.com/cdn-cgi/trace";
const PROXY_PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const PER_TRACKER_TIMEOUT: Duration = Duration::from_secs(3);
const LOG_TAIL_BYTES: u64 = 1024 * 1024;
#[cfg(not(target_os = "android"))]
const TOOLS_CACHE_TTL: Duration = Duration::from_secs(300);
#[cfg(not(target_os = "android"))]
const TOOLS_MISSING_RETRY: Duration = Duration::from_secs(10);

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
        let locale = user_cfg
            .get("locale")
            .and_then(Value::as_str)
            .unwrap_or("auto");
        let live = engine_running.then(engine::startup_snapshot).flatten();
        cats.push(HealthCategory::from_checks(
            "general",
            check_general(&options, live.as_ref(), engine_running, locale),
        ));
    }

    if want("network") {
        let checks = check_network(
            &options,
            user_cfg.get("proxy"),
            slow_probes,
            kad_snap.as_ref(),
            bt_snap.as_ref(),
        )
        .await;
        cats.push(HealthCategory::from_checks("network", checks));
    }

    if want("bittorrent") {
        let checks = check_bittorrent(&options, bt_snap.as_ref(), &tracker_urls, slow_probes).await;
        cats.push(HealthCategory::from_checks("bittorrent", checks));
    }

    if want("disk") {
        let dir = options.dir();
        let alloc = options
            .get_str("file-allocation")
            .unwrap_or("falloc")
            .to_string();
        let remembered = remembered_dirs(user_cfg);
        let checks =
            tokio::task::spawn_blocking(move || check_disk_sync(&dir, &alloc, &remembered))
                .await
                .unwrap_or_default();
        cats.push(HealthCategory::from_checks("disk", checks));
    }

    if want("system") {
        let prevent_sleep = parse_boolish(user_cfg.get("prevent-sleep-while-downloading"), true);
        cats.push(HealthCategory::from_checks(
            "system",
            check_system(&platform, prevent_sleep),
        ));
    }

    if want("config") {
        let snapshot = engine::startup_snapshot();
        cats.push(HealthCategory::from_checks(
            "config",
            check_config(system_cfg, user_cfg, &options, snapshot.as_ref()),
        ));
    }

    if want("logs") {
        let log_dir_owned = log_dir.to_path_buf();
        let checks = tokio::task::spawn_blocking(move || check_logs(&log_dir_owned))
            .await
            .unwrap_or_default();
        cats.push(HealthCategory::from_checks("logs", checks));
    }

    #[cfg(not(target_os = "android"))]
    if want("tools") {
        let checks = check_tools().await;
        cats.push(HealthCategory::from_checks("tools", checks));
    }

    let overall_status = cats
        .iter()
        .map(|c| c.status)
        .fold(HealthStatus::Ok, HealthStatus::worst);

    let generated_at_ms = risuko_util::now_ms();

    HealthReport {
        generated_at_ms,
        engine_running,
        overall_status,
        categories: cats,
        log_path: log_dir.to_string_lossy().into_owned(),
    }
}

fn parse_boolish(v: Option<&Value>, default: bool) -> bool {
    v.and_then(json_bool).unwrap_or(default)
}

fn started_open_to_websites(live: &HashMap<String, Value>) -> bool {
    let secret = live.get("rpc-secret").and_then(Value::as_str);
    parse_boolish(live.get(ALLOW_ORIGIN_ALL_KEY), false) && secret.unwrap_or("").is_empty()
}

fn check_general(
    options: &EngineOptions,
    live: Option<&HashMap<String, Value>>,
    running: bool,
    locale: &str,
) -> Vec<HealthCheck> {
    let mut out = Vec::new();
    if running {
        let secs = engine::engine_uptime().map(|d| d.as_secs()).unwrap_or(0);
        out.push(
            HealthCheck::ok("engine-running", "Engine is running")
                .with_details(json!({ "uptimeSeconds": secs })),
        );
    } else {
        out.push(HealthCheck::fail(
            "engine-running",
            "Engine is not running",
            Some(HealthFix::restart_engine()),
        ));
    }

    out.push(
        HealthCheck::ok("app-version", format!("Risuko {APP_VERSION}"))
            .with_details(json!({ "version": APP_VERSION })),
    );

    let port = options.rpc_listen_port();
    let host = options.rpc_host();
    out.push(
        HealthCheck::ok("rpc-endpoint", format!("RPC bound to {host}:{port}"))
            .with_details(json!({ "host": host, "port": port })),
    );

    let no_secret = options.rpc_secret().is_empty();
    if no_secret && !risuko_engine::engine::rpc::is_loopback_host(&host) {
        out.push(HealthCheck::warn(
            "rpc-secret",
            "RPC secret is empty and host is not loopback",
            Some(HealthFix::open_pref("advanced")),
        ));
    } else if (no_secret && options.get_bool(ALLOW_ORIGIN_ALL_KEY).unwrap_or(false))
        || live.is_some_and(started_open_to_websites)
    {
        out.push(HealthCheck::warn(
            "rpc-secret",
            crate::i18n::I18n::new(locale).t("preferences.rpc-allow-origin-all-warning"),
            Some(HealthFix::open_pref("rpc-allow-origin-all")),
        ));
    } else {
        out.push(HealthCheck::ok(
            "rpc-secret",
            "RPC interface protected (loopback-only or secret set)",
        ));
    }
    out
}

fn bt_listen_port_check(ports: &[u16], bt: Option<&BtHealthSnapshot>) -> HealthCheck {
    const ID: &str = "listen-port";
    let Some(&first) = ports.first() else {
        return HealthCheck::warn(
            ID,
            "BT listen port is not configured",
            Some(HealthFix::open_pref("advanced")),
        );
    };
    match bt.map(|snap| snap.listen_port).filter(|port| *port != 0) {
        Some(bound) if !ports.contains(&bound) => HealthCheck::warn(
            ID,
            format!(
                "BT is listening on port {bound} because the configured ports were unavailable"
            ),
            Some(HealthFix::open_pref("advanced")),
        ),
        Some(bound) => HealthCheck::ok(ID, format!("BT listen port: {bound}")),
        None => HealthCheck::skipped(
            ID,
            format!("BT listen port: {first} (BT session not started yet)"),
        ),
    }
}

fn dht_listen_port_check(configured: u64, bt: Option<&BtHealthSnapshot>) -> HealthCheck {
    const ID: &str = "dht-listen-port";
    if !(1..=65535).contains(&configured) {
        return HealthCheck::warn(
            ID,
            "DHT listen port is not configured",
            Some(HealthFix::open_pref("advanced")),
        );
    }
    let Some(snap) = bt else {
        return HealthCheck::skipped(
            ID,
            format!("DHT listen port: {configured} (BT session not started yet)"),
        );
    };
    if !snap.dht_active {
        return HealthCheck::skipped(ID, "DHT disabled");
    }
    let details = json!({
        "configured": configured,
        "bound": snap.dht_port,
    });
    match snap.dht_port {
        Some(bound) if u64::from(bound) == configured => {
            HealthCheck::ok(ID, format!("DHT listen port: {bound}")).with_details(details)
        }
        Some(bound) => HealthCheck::warn(
            ID,
            format!("DHT is listening on port {bound} because port {configured} was unavailable"),
            Some(HealthFix::open_pref("advanced")),
        )
        .with_details(details),
        None => HealthCheck::skipped(
            ID,
            "DHT is routed through the P2P proxy and has no local listen port",
        )
        .with_details(details),
    }
}

async fn check_network(
    options: &EngineOptions,
    proxy_config: Option<&Value>,
    slow: bool,
    kad: Option<&KadHealthSnapshot>,
    bt: Option<&BtHealthSnapshot>,
) -> Vec<HealthCheck> {
    let mut out = vec![
        bt_listen_port_check(&options.bt_listen_ports(), bt),
        dht_listen_port_check(options.dht_listen_port().map_or(0, u64::from), bt),
    ];

    if options.bt_listen_v6() {
        out.push(HealthCheck::ok("ipv6", "IPv6 listener enabled"));
    } else {
        out.push(HealthCheck::skipped("ipv6", "IPv6 listener disabled"));
    }

    out.push(check_ed2k_kad(options, kad));

    let normalized_proxy = proxy_config
        .map(risuko_engine::config::normalize_proxy_config)
        .unwrap_or_else(|| json!({}));
    let http_profile = normalized_proxy.get("http").and_then(Value::as_object);
    let http_enabled = http_profile
        .and_then(|profile| profile.get("enable"))
        .map(|value| parse_boolish(Some(value), false))
        .unwrap_or(false);
    let http_server = http_profile
        .and_then(|profile| profile.get("server"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let http_profile_is_explicit =
        proxy_config.is_some_and(risuko_engine::config::proxy_http_profile_is_explicit);
    let http_proxy = if http_enabled && !http_server.is_empty() {
        http_server
    } else if !http_profile_is_explicit {
        options.get_str("all-proxy").unwrap_or("").trim()
    } else {
        ""
    };
    let http_bypass = if http_enabled && !http_server.is_empty() {
        http_profile
            .and_then(|profile| profile.get("bypass"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
    } else if !http_profile_is_explicit {
        options.get_str("no-proxy").unwrap_or("").trim()
    } else {
        ""
    };
    let p2p_proxy = options.get_str("p2p-proxy").unwrap_or("").trim();
    let p2p_bypass = options.get_str("p2p-no-proxy").unwrap_or("").trim();
    let p2p_udp_proxy = options.get_str("p2p-udp-proxy").unwrap_or("").trim();
    let p2p_udp_bypass = options.get_str("p2p-udp-no-proxy").unwrap_or("").trim();
    let udp_differs = p2p_udp_proxy != p2p_proxy || p2p_udp_bypass != p2p_bypass;

    let (http, p2p, p2p_udp) = tokio::join!(
        check_proxy_profile("proxy", "HTTP", http_proxy, http_bypass, slow),
        check_proxy_profile("p2p-proxy", "P2P", p2p_proxy, p2p_bypass, slow),
        async {
            if udp_differs {
                Some(
                    check_proxy_profile(
                        "p2p-udp-proxy",
                        "P2P UDP",
                        p2p_udp_proxy,
                        p2p_udp_bypass,
                        slow,
                    )
                    .await,
                )
            } else {
                None
            }
        }
    );
    out.push(http);
    out.push(p2p);
    out.extend(p2p_udp);
    out
}

fn redact_proxy_url(value: &str) -> String {
    let value = value.trim();
    if let Ok(mut url) = risuko_http::Url::parse(value) {
        let _ = url.set_username("");
        let _ = url.set_password(None);
        return url.to_string().trim_end_matches('/').to_string();
    }
    let Some((scheme, remainder)) = value.split_once("://") else {
        return "<invalid proxy>".to_string();
    };
    let authority_end = remainder.find(['/', '?', '#']).unwrap_or(remainder.len());
    let authority = &remainder[..authority_end];
    let host = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    if host.is_empty() || scheme.is_empty() {
        "<invalid proxy>".to_string()
    } else {
        format!("{}://{}", scheme.to_ascii_lowercase(), host)
    }
}

async fn check_proxy_profile(
    id: &'static str,
    label: &'static str,
    proxy: &str,
    bypass: &str,
    slow: bool,
) -> HealthCheck {
    if proxy.is_empty() {
        return HealthCheck::skipped(id, format!("No {label} proxy configured"));
    }
    let display = redact_proxy_url(proxy);
    let details = json!({
        "profile": label.to_ascii_lowercase(),
        "proxy": display,
        "bypass": bypass,
    });
    if risuko_http::Proxy::all(proxy).is_err() {
        return HealthCheck::fail(
            id,
            format!("{label} proxy URL is invalid ({display})"),
            Some(HealthFix::open_pref("advanced")),
        )
        .with_details(details);
    }
    if slow {
        return probe_proxy_reachability(id, label, proxy)
            .await
            .with_details(details);
    }
    let message = if label.starts_with("P2P") {
        format!(
            "{label} proxy configured ({display}); SOCKS5/SOCKS5H is required for UDP DHT, trackers, and uTP"
        )
    } else {
        format!("HTTP proxy configured ({display})")
    };
    HealthCheck::ok(id, message).with_details(details)
}

fn check_ed2k_kad(options: &EngineOptions, kad: Option<&KadHealthSnapshot>) -> HealthCheck {
    let configured_port = match options.ed2k_kad_port_checked() {
        Ok(port) => port,
        Err(error) => {
            return HealthCheck::fail(
                "ed2k-kad",
                format!("ED2K Kad configuration error: {error}"),
                Some(HealthFix::open_pref("advanced")),
            );
        }
    };
    let Some(snapshot) = kad else {
        if !options.ed2k_enable_kad() {
            return HealthCheck::skipped("ed2k-kad", "ED2K Kad source discovery is disabled");
        }
        return HealthCheck::warn(
            "ed2k-kad",
            format!("ED2K Kad is enabled on UDP {configured_port}, but the engine is not running"),
            Some(HealthFix::restart_engine()),
        );
    };
    let details = json!({
        "enabled": snapshot.enabled,
        "bound": snapshot.bound,
        "state": snapshot.state,
        "port": snapshot.udp_port,
        "routingContacts": snapshot.routing_contacts,
        "cachedContacts": snapshot.cached_contacts,
        "lastBootstrapAtMs": snapshot.last_bootstrap_at_ms,
        "lastLookupAtMs": snapshot.last_lookup_at_ms,
        "lastLookupSuccess": snapshot.last_lookup_success,
        "lastError": snapshot.last_error,
    });
    if snapshot.bound {
        if !options.ed2k_enable_kad() {
            return HealthCheck::warn(
                "ed2k-kad",
                format!(
                    "ED2K Kad remains bound on UDP {} until the engine is restarted",
                    snapshot.udp_port
                ),
                Some(HealthFix::restart_engine()),
            )
            .with_details(details);
        }
        if configured_port != snapshot.udp_port {
            return HealthCheck::warn(
                "ed2k-kad",
                format!(
                    "ED2K Kad is running on UDP {}; configured UDP {} applies after restart",
                    snapshot.udp_port, configured_port
                ),
                Some(HealthFix::restart_engine()),
            )
            .with_details(details);
        }
    }
    match snapshot.state {
        KadState::Disabled => {
            if options.ed2k_enable_kad() {
                HealthCheck::warn(
                    "ed2k-kad",
                    format!(
                        "ED2K Kad is enabled on UDP {configured_port}, but the service is not running"
                    ),
                    Some(HealthFix::restart_engine()),
                )
                .with_details(details)
            } else {
                HealthCheck::skipped("ed2k-kad", "ED2K Kad source discovery is disabled")
                    .with_details(details)
            }
        }
        KadState::Ready if snapshot.bound && snapshot.routing_contacts > 0 => HealthCheck::ok(
            "ed2k-kad",
            format!(
                "ED2K Kad ready on UDP {} ({} routing contacts)",
                snapshot.udp_port, snapshot.routing_contacts
            ),
        )
        .with_details(details),
        KadState::Bootstrapping => HealthCheck::warn(
            "ed2k-kad",
            format!(
                "ED2K Kad is bootstrapping on UDP {} ({} routing contacts)",
                snapshot.udp_port, snapshot.routing_contacts
            ),
            None,
        )
        .with_details(details),
        KadState::Searching => HealthCheck::warn(
            "ed2k-kad",
            format!(
                "ED2K Kad is searching on UDP {} ({} routing contacts)",
                snapshot.udp_port, snapshot.routing_contacts
            ),
            None,
        )
        .with_details(details),
        KadState::Timeout => HealthCheck::warn(
            "ed2k-kad",
            "ED2K Kad lookup timed out; ED2K server discovery remains available",
            Some(HealthFix::open_pref("advanced")),
        )
        .with_details(details),
        KadState::Error if snapshot.bound => HealthCheck::warn(
            "ed2k-kad",
            format!(
                "ED2K Kad lookup failed on UDP {}: {}; ED2K server discovery remains available",
                snapshot.udp_port,
                snapshot.last_error.as_deref().unwrap_or("unknown error")
            ),
            Some(HealthFix::open_pref("advanced")),
        )
        .with_details(details),
        KadState::Error => HealthCheck::fail(
            "ed2k-kad",
            format!(
                "ED2K Kad could not bind UDP {}: {}",
                snapshot.udp_port,
                snapshot.last_error.as_deref().unwrap_or("unknown error")
            ),
            Some(HealthFix::open_pref("advanced")),
        )
        .with_details(details),
        KadState::Ready if snapshot.bound => HealthCheck::warn(
            "ed2k-kad",
            format!(
                "ED2K Kad is bound on UDP {} but has not learned any routing contacts yet",
                snapshot.udp_port
            ),
            None,
        )
        .with_details(details),
        KadState::Ready => HealthCheck::warn(
            "ed2k-kad",
            format!("ED2K Kad is not bound on UDP {}", snapshot.udp_port),
            Some(HealthFix::open_pref("advanced")),
        )
        .with_details(details),
        KadState::Stopped => HealthCheck::warn(
            "ed2k-kad",
            "ED2K Kad service is stopped",
            Some(HealthFix::restart_engine()),
        )
        .with_details(details),
    }
}

async fn probe_proxy_reachability(id: &str, label: &str, proxy_url: &str) -> HealthCheck {
    use risuko_http::{ClientBuilder, Method, Proxy};

    let Ok(proxy) = Proxy::all(proxy_url) else {
        return HealthCheck::fail(
            id,
            format!("{label} proxy URL could not be parsed"),
            Some(HealthFix::open_pref("advanced")),
        );
    };
    let Ok(client) = ClientBuilder::new()
        .proxy(proxy)
        .timeout(PROXY_PROBE_TIMEOUT)
        .connect_timeout(PROXY_PROBE_TIMEOUT)
        .build()
    else {
        return HealthCheck::fail(
            id,
            format!("{label} proxy client could not be initialized"),
            Some(HealthFix::open_pref("advanced")),
        );
    };
    match client.request(Method::HEAD, PROXY_PROBE_URL).send().await {
        Ok(resp) => {
            let status = resp.status();
            if status.is_success() || status.is_redirection() {
                HealthCheck::ok(
                    id,
                    format!(
                        "{label} proxy reachable ({}, HTTP {})",
                        redact_proxy_url(proxy_url),
                        status.as_u16()
                    ),
                )
            } else {
                HealthCheck::warn(
                    id,
                    format!(
                        "{label} proxy returned HTTP {} for probe ({})",
                        status.as_u16(),
                        redact_proxy_url(proxy_url)
                    ),
                    Some(HealthFix::open_pref("advanced")),
                )
            }
        }
        Err(_) => HealthCheck::fail(
            id,
            format!(
                "{label} proxy probe failed via {}",
                redact_proxy_url(proxy_url)
            ),
            Some(HealthFix::open_pref("advanced")),
        ),
    }
}

fn fmt_opt<T: std::fmt::Display>(v: Option<T>, fallback: &str) -> String {
    v.map(|x| x.to_string()).unwrap_or_else(|| fallback.into())
}

async fn check_bittorrent(
    options: &EngineOptions,
    bt: Option<&BtHealthSnapshot>,
    tracker_urls: &[String],
    slow: bool,
) -> Vec<HealthCheck> {
    let mut out = Vec::new();
    const BOOTSTRAP_WINDOW_SECS: u64 = 60;
    let uptime_secs = engine::engine_uptime().map(|d| d.as_secs()).unwrap_or(0);
    let bootstrapping = uptime_secs < BOOTSTRAP_WINDOW_SECS;

    out.push(HealthCheck::ok(
        "encryption-policy",
        format!("Encryption: {}", options.bt_encryption_policy()),
    ));

    match (options.bt_enable_upnp(), bt) {
        (false, _) => out.push(HealthCheck::skipped(
            "upnp",
            "UPnP / NAT-PMP port forwarding disabled",
        )),
        (true, None) => out.push(HealthCheck::skipped(
            "upnp",
            "UPnP / NAT-PMP enabled (BT session not started yet)",
        )),
        (true, Some(snap)) if snap.upnp_mappings + snap.natpmp_mappings > 0 => out.push(
            HealthCheck::ok(
                "upnp",
                format!(
                    "Port forwarding active — {} UPnP, {} NAT-PMP/PCP mapping(s) confirmed",
                    snap.upnp_mappings, snap.natpmp_mappings
                ),
            )
            .with_details(json!({
                "mappings": snap.upnp_mappings,
                "natpmpMappings": snap.natpmp_mappings,
                "listenPort": snap.listen_port,
            })),
        ),
        (true, Some(snap)) if snap.upnp_attempts == 0 || snap.natpmp_attempts == 0 => out.push(
            HealthCheck::skipped("upnp", "UPnP / NAT-PMP negotiating with router…"),
        ),
        (true, Some(_)) => out.push(HealthCheck::warn(
            "upnp",
            "UPnP / NAT-PMP enabled but the router answered neither — it may not support them or has them disabled",
            None,
        )),
    }

    match (options.bt_enable_lsd(), bt) {
        (false, _) => out.push(HealthCheck::skipped(
            "lsd",
            "Local Service Discovery disabled",
        )),
        (true, None) => out.push(HealthCheck::skipped(
            "lsd",
            "LSD enabled (BT session not started yet)",
        )),
        (true, Some(snap)) if snap.lsd_active => {
            out.push(HealthCheck::ok("lsd", "Local Service Discovery active"))
        }
        (true, Some(_)) => out.push(HealthCheck::warn(
            "lsd",
            "LSD enabled but listener failed to start (no multicast?)",
            None,
        )),
    }

    if let Some(snap) = bt {
        out.push(
            HealthCheck::ok(
                "bt-session",
                format!(
                    "BT listening on port {} — {} torrent(s) loaded",
                    snap.listen_port, snap.torrents
                ),
            )
            .with_details(json!({
                "listenPort": snap.listen_port,
                "torrents": snap.torrents,
            })),
        );
        let dht_check = if !snap.dht_active {
            HealthCheck::skipped("dht", "DHT disabled")
        } else if snap.dht_nodes == 0 && bootstrapping {
            HealthCheck::skipped("dht", "DHT bootstrapping…")
        } else if snap.dht_nodes == 0 {
            HealthCheck::warn(
                "dht",
                "DHT enabled but no nodes in routing table (UDP blocked?)",
                None,
            )
        } else if snap.dht_nodes < 8 {
            HealthCheck::warn(
                "dht",
                format!("DHT routing table sparse: {} node(s)", snap.dht_nodes),
                None,
            )
        } else {
            HealthCheck::ok(
                "dht",
                format!("DHT healthy — {} nodes in routing table", snap.dht_nodes),
            )
        };
        out.push(dht_check.with_details(json!({
            "active": snap.dht_active,
            "nodes": snap.dht_nodes,
            "nodeIdCompliant": snap.dht_node_id_compliant,
        })));
    }

    let max_peers = options.bt_max_peers_per_torrent();
    let max_outstanding = options.bt_max_outstanding_per_peer();
    out.push(
        HealthCheck::ok(
            "bt-tuning",
            format!(
                "Max peers/torrent: {}, max outstanding/peer: {}",
                fmt_opt(max_peers, "default"),
                fmt_opt(max_outstanding, "default"),
            ),
        )
        .with_details(json!({
            "maxPeersPerTorrent": max_peers,
            "maxOutstandingPerPeer": max_outstanding,
        })),
    );

    if tracker_urls.is_empty() {
        out.push(HealthCheck::skipped(
            "trackers",
            "No active BT torrents — tracker probe skipped",
        ));
    } else if !slow {
        out.push(
            HealthCheck::skipped(
                "trackers",
                format!(
                    "{} unique tracker(s) configured — enable deep probes to test reachability",
                    tracker_urls.len()
                ),
            )
            .with_details(json!({ "trackers": tracker_urls.len() })),
        );
    } else {
        out.push(probe_trackers(tracker_urls, options).await);
    }

    out
}

fn tracker_probe_client(
    url: &str,
    proxy: &risuko_http::ProxyConnector,
) -> Result<risuko_http::Client, String> {
    let mut builder = risuko_bt::tracker::http::probe_client_builder(url)
        .timeout(PER_TRACKER_TIMEOUT)
        .connect_timeout(PER_TRACKER_TIMEOUT);
    if let Some(route) = proxy.proxy() {
        builder = builder.proxy(route);
    }
    if let Some(bypass) = proxy.no_proxy() {
        builder = builder.no_proxy(bypass);
    }
    builder.build().map_err(|e| e.to_string())
}

async fn probe_one_tracker(url: String, proxy: risuko_http::ProxyConnector) -> &'static str {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("udp://") || lower.starts_with("ws://") || lower.starts_with("wss://") {
        return "skipped";
    }
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return "skipped";
    }
    let Ok(client) = tracker_probe_client(&url, &proxy) else {
        return "fail";
    };
    match client.request(risuko_http::Method::HEAD, &url).send().await {
        Ok(resp) => {
            let s = resp.status();
            if s.is_success() || s.is_redirection() || s.as_u16() == 400 {
                "ok"
            } else {
                "warn"
            }
        }
        Err(_) => "fail",
    }
}

async fn probe_trackers(urls: &[String], options: &EngineOptions) -> HealthCheck {
    use tokio::task::JoinSet;

    const MAX_CONCURRENCY: usize = 8;
    const MAX_PROBED_TRACKERS: usize = 50;

    let proxy = match options.p2p_proxy_connector() {
        Ok(proxy) => proxy,
        Err(e) => {
            return HealthCheck::skipped(
                "trackers",
                format!("P2P proxy is misconfigured ({e}) — tracker probe skipped"),
            );
        }
    };

    let mut ok = 0usize;
    let mut warn = 0usize;
    let mut fail = 0usize;
    let mut skipped = 0usize;
    let mut iter = urls.iter().take(MAX_PROBED_TRACKERS).cloned();
    let mut set: JoinSet<&'static str> = JoinSet::new();
    for _ in 0..MAX_CONCURRENCY {
        if let Some(url) = iter.next() {
            set.spawn(probe_one_tracker(url, proxy.clone()));
        } else {
            break;
        }
    }
    while let Some(joined) = set.join_next().await {
        match joined.unwrap_or("fail") {
            "ok" => ok += 1,
            "warn" => warn += 1,
            "fail" => fail += 1,
            _ => skipped += 1,
        }
        if let Some(url) = iter.next() {
            set.spawn(probe_one_tracker(url, proxy.clone()));
        }
    }
    let total = ok + warn + fail + skipped;
    let details = json!({
        "total": total,
        "ok": ok,
        "warn": warn,
        "fail": fail,
        "skipped": skipped,
        "notProbed": urls.len().saturating_sub(MAX_PROBED_TRACKERS),
    });
    let msg =
        format!("Trackers: {ok} ok, {warn} warn, {fail} fail, {skipped} skipped (of {total})");
    let check = if fail > 0 && ok == 0 {
        HealthCheck::fail("trackers", msg, None)
    } else if fail > 0 || warn > 0 {
        HealthCheck::warn("trackers", msg, None)
    } else if ok == 0 {
        HealthCheck::skipped("trackers", msg)
    } else {
        HealthCheck::ok("trackers", msg)
    };
    check.with_details(details)
}

fn remembered_dirs(user_cfg: &Map<String, Value>) -> Vec<String> {
    let mut dirs = Vec::new();
    for key in ["favorite-directories", "history-directories"] {
        let listed = user_cfg.get(key).and_then(Value::as_array);
        for path in listed.into_iter().flatten().filter_map(Value::as_str) {
            if !path.is_empty() && !dirs.iter().any(|seen| seen == path) {
                dirs.push(path.to_string());
            }
        }
    }
    dirs
}

fn unusable_dir_reason(path: &Path) -> Option<&'static str> {
    if !path.exists() {
        Some("no longer exists")
    } else if !path.is_dir() {
        Some("is not a folder")
    } else if path
        .metadata()
        .map(|meta| meta.permissions().readonly())
        .unwrap_or(true)
    {
        Some("is not writable")
    } else {
        None
    }
}

fn probe_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(
        ".risuko-health-probe-{}",
        risuko_util::format_uuid_v4(rand::random())
    ));
    let ok = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .and_then(|mut f| {
            f.write_all(b"probe")?;
            f.flush()
        })
        .is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

fn probe_dir(id: &str, path: &str) -> HealthCheck {
    if path.is_empty() {
        return HealthCheck::fail(
            id,
            "Download directory is not configured",
            Some(HealthFix::open_pref("basic")),
        );
    }
    let p = Path::new(path);
    if !p.exists() {
        return HealthCheck::fail(
            id,
            format!("Path does not exist: {path}"),
            Some(HealthFix::open_pref("basic")),
        );
    }
    if !p.is_dir() {
        return HealthCheck::fail(
            id,
            format!("Path is not a directory: {path}"),
            Some(HealthFix::open_pref("basic")),
        );
    }
    if !probe_writable(p) {
        return HealthCheck::fail(
            id,
            format!("Directory is not writable: {path}"),
            Some(HealthFix::open_pref("basic")),
        );
    }

    let (free, total) = (
        risuko_util::available_space(p).ok(),
        risuko_util::total_space(p).ok(),
    );
    let mut details = json!({ "path": path });
    if let (Some(free_b), Some(total_b)) = (free, total) {
        details["freeBytes"] = json!(free_b);
        details["totalBytes"] = json!(total_b);
        let pct = if total_b > 0 {
            (free_b as f64 / total_b as f64) * 100.0
        } else {
            100.0
        };
        let msg = format!(
            "{path} — {} free of {} ({pct:.1}%)",
            bytes_to_size(free_b),
            bytes_to_size(total_b)
        );
        if free_b < 1024 * 1024 * 1024 || pct < 5.0 {
            return HealthCheck::fail(id, msg, Some(HealthFix::open_pref("basic")))
                .with_details(details);
        }
        if free_b < 5 * 1024 * 1024 * 1024 || pct < 10.0 {
            return HealthCheck::warn(id, msg, None).with_details(details);
        }
        return HealthCheck::ok(id, msg).with_details(details);
    }
    HealthCheck::ok(id, format!("{path} writable (free space unknown)")).with_details(details)
}

fn check_disk_sync(dir: &str, alloc: &str, remembered: &[String]) -> Vec<HealthCheck> {
    let mut out = vec![
        probe_dir("download-dir", dir),
        HealthCheck::ok("file-allocation", format!("File allocation: {alloc}")),
    ];
    for (i, path) in remembered.iter().enumerate() {
        if path == dir {
            continue;
        }
        if let Some(problem) = unusable_dir_reason(Path::new(path)) {
            out.push(HealthCheck::warn(
                &format!("recent-dir-{i}"),
                format!("A recent or favourite download folder {problem}: {path}"),
                Some(HealthFix::open_pref("basic")),
            ));
        }
    }
    out
}

fn check_system(
    platform: &HealthPlatformContext,
    prevent_sleep_while_downloading: bool,
) -> Vec<HealthCheck> {
    let mut out = Vec::new();
    out.push(HealthCheck::ok(
        "vault",
        if platform.vault_enabled {
            "OS keychain active"
        } else {
            "File fallback (OS keychain unavailable)"
        },
    ));
    if let Some(auto) = platform.autostart_enabled {
        if auto {
            out.push(HealthCheck::ok("autostart", "Launch at login enabled"));
        } else {
            out.push(HealthCheck::skipped(
                "autostart",
                "Launch at login disabled",
            ));
        }
    }
    if !prevent_sleep_while_downloading {
        out.push(HealthCheck::skipped(
            "sleep-inhibit",
            "Sleep inhibit disabled in preferences",
        ));
    } else if platform.sleep_inhibit_active {
        out.push(HealthCheck::ok("sleep-inhibit", "Sleep inhibit active"));
    } else {
        out.push(HealthCheck::skipped(
            "sleep-inhibit",
            "Sleep inhibit enabled (will activate during downloads)",
        ));
    }
    out
}

fn check_config(
    system: &Map<String, Value>,
    user: &Map<String, Value>,
    options: &EngineOptions,
    snapshot: Option<&HashMap<String, Value>>,
) -> Vec<HealthCheck> {
    let mut out = Vec::new();
    match snapshot {
        None => {
            out.push(HealthCheck::skipped(
                "startup-key-drift",
                "Engine has not started yet",
            ));
        }
        Some(snap) => {
            let mut drifted = Vec::new();
            for key in risuko_engine::config::keys::startup_only_keys() {
                let current = system
                    .get(key)
                    .or_else(|| user.get(key))
                    .cloned()
                    .unwrap_or(Value::Null);
                let prev = snap.get(key).cloned().unwrap_or(Value::Null);
                if current != prev {
                    drifted.push(key.clone());
                }
            }
            if drifted.is_empty() {
                out.push(HealthCheck::ok(
                    "startup-key-drift",
                    "All startup-only keys match the running engine",
                ));
            } else {
                out.push(
                    HealthCheck::warn(
                        "startup-key-drift",
                        format!(
                            "{} startup-only key(s) changed since the engine started — restart to apply",
                            drifted.len()
                        ),
                        Some(HealthFix::restart_engine()),
                    )
                    .with_details(json!({ "keys": drifted })),
                );
            }
        }
    }
    let allow_any = options.get_bool("rpc-allow-any-dir").unwrap_or(false);
    out.push(if allow_any {
        HealthCheck::warn(
            "rpc-path-confinement",
            "RPC clients can write to any local path",
            Some(HealthFix::open_pref("rpc-allow-any-dir")),
        )
    } else {
        HealthCheck::ok("rpc-path-confinement", "RPC confined to download folders")
    });
    out
}

fn tail_count_levels(path: &Path) -> std::io::Result<(usize, usize)> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let start = len.saturating_sub(LOG_TAIL_BYTES);
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    f.take(LOG_TAIL_BYTES).read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf);
    let mut errors = 0usize;
    let mut warnings = 0usize;
    for line in text.lines() {
        match scan_log_line(line).1 {
            "error" => errors += 1,
            "warn" => warnings += 1,
            _ => {}
        }
    }
    Ok((errors, warnings))
}

fn check_logs(log_dir: &Path) -> Vec<HealthCheck> {
    let mut out = Vec::new();
    if !log_dir.exists() {
        out.push(HealthCheck::warn(
            "log-dir",
            format!("Log directory missing: {}", log_dir.display()),
            None,
        ));
        return out;
    }
    out.push(HealthCheck::ok(
        "log-dir",
        format!("Log directory: {}", log_dir.display()),
    ));
    let latest = std::fs::read_dir(log_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            is_valid_log_filename(&name)
                && e.file_type()
                    .map(|kind| kind.is_file() && !kind.is_symlink())
                    .unwrap_or(false)
        })
        .filter_map(|e| {
            let path = e.path();
            let mtime = e.metadata().and_then(|m| m.modified()).ok()?;
            Some((path, mtime))
        })
        .max_by_key(|(_, m)| *m);
    let Some((path, _)) = latest else {
        out.push(HealthCheck::skipped("log-file", "No log files yet"));
        return out;
    };
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let (errs, warns) = tail_count_levels(&path).unwrap_or((0, 0));
    let details = json!({
        "path": path.to_string_lossy(),
        "sizeBytes": size,
        "errorCount": errs,
        "warnCount": warns,
    });
    let msg = format!(
        "{} — {} (errors: {errs}, warnings: {warns})",
        path.file_name().unwrap_or_default().to_string_lossy(),
        bytes_to_size(size)
    );
    let check = if errs > 0 || warns > 5 {
        HealthCheck::warn("log-file", msg, Some(HealthFix::open_log_dir()))
    } else {
        HealthCheck::ok("log-file", msg)
    };
    out.push(check.with_details(details));
    out
}

#[cfg(not(target_os = "android"))]
#[derive(Clone)]
struct ToolFacts {
    yt_dlp: Option<String>,
    ffmpeg: Option<String>,
}

#[cfg(not(target_os = "android"))]
static TOOLS_CACHE: Mutex<Option<(Instant, ToolFacts)>> = Mutex::new(None);

#[cfg(not(target_os = "android"))]
fn cached_tool_facts() -> Option<ToolFacts> {
    let cache = TOOLS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let (at, facts) = cache.as_ref()?;
    let ttl = if facts.yt_dlp.is_some() && facts.ffmpeg.is_some() {
        TOOLS_CACHE_TTL
    } else {
        TOOLS_MISSING_RETRY
    };
    (at.elapsed() < ttl).then(|| facts.clone())
}

#[cfg(not(target_os = "android"))]
async fn probe_tool_facts() -> ToolFacts {
    let yt_dlp = media::probe_output("yt-dlp", "--version")
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            let version = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if version.is_empty() {
                "unknown".to_string()
            } else {
                version
            }
        });
    let ffmpeg = match media::find_ffmpeg().await {
        Some(path) => Some(
            media::probe_output(&path, "-version")
                .await
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .and_then(|s| s.lines().next().map(|l| l.trim().to_string()))
                .unwrap_or_else(|| "unknown".to_string()),
        ),
        None => None,
    };
    ToolFacts { yt_dlp, ffmpeg }
}

#[cfg(not(target_os = "android"))]
async fn check_tools() -> Vec<HealthCheck> {
    let facts = match cached_tool_facts() {
        Some(facts) => facts,
        None => {
            let facts = probe_tool_facts().await;
            *TOOLS_CACHE.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((Instant::now(), facts.clone()));
            facts
        }
    };
    let mut out = Vec::new();
    match &facts.yt_dlp {
        Some(version) => out.push(
            HealthCheck::ok("yt-dlp", format!("yt-dlp available ({version})"))
                .with_details(json!({ "version": version })),
        ),
        None => out.push(HealthCheck::fail(
            "yt-dlp",
            "yt-dlp not found in PATH — media-site downloads will fail",
            None,
        )),
    }
    match &facts.ffmpeg {
        Some(version) => out.push(
            HealthCheck::ok("ffmpeg", format!("ffmpeg available ({version})"))
                .with_details(json!({ "version": version })),
        ),
        None => out.push(HealthCheck::warn(
            "ffmpeg",
            "ffmpeg not found in PATH — media downloads fall back to single-file quality (no video+audio merge)",
            None,
        )),
    }
    out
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

    #[test]
    fn web_origin_opt_in_warns_only_without_a_secret() {
        let mut options = EngineOptions::from_config(&Map::new(), &Map::new());
        options.set("rpc-allow-origin-all".into(), json!(true));
        for (secret, expected) in [("", HealthStatus::Warn), ("secret", HealthStatus::Ok)] {
            options.set("rpc-secret".into(), json!(secret));
            let checks = check_general(&options, None, true, "en-US");
            let rpc = checks.iter().find(|c| c.id == "rpc-secret").unwrap();
            assert_eq!(rpc.status, expected);
        }
    }

    #[test]
    fn web_origin_warning_stays_until_the_open_listener_is_gone() {
        let options = EngineOptions::from_config(&Map::new(), &Map::new());
        for (secret, expected) in [("", HealthStatus::Warn), ("secret", HealthStatus::Ok)] {
            let live = HashMap::from([
                (ALLOW_ORIGIN_ALL_KEY.to_string(), json!(true)),
                ("rpc-secret".to_string(), json!(secret)),
            ]);
            let checks = check_general(&options, Some(&live), true, "en-US");
            let rpc = checks.iter().find(|c| c.id == "rpc-secret").unwrap();
            assert_eq!(rpc.status, expected);
        }
    }

    #[tokio::test]
    async fn general_checks_include_app_version_and_loopback_rpc() {
        let _turn = crate::ENGINE_TESTS.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let report = run_health_checks(
            &Map::new(),
            &Map::new(),
            dir.path(),
            Some(&["general".to_string()]),
            false,
            HealthPlatformContext::default(),
        )
        .await;
        let checks = &report.categories[0].checks;
        assert!(checks.iter().any(|c| c.id == "app-version"));
        let rpc = checks.iter().find(|c| c.id == "rpc-secret").unwrap();
        assert_eq!(rpc.status, HealthStatus::Ok);
    }
}
