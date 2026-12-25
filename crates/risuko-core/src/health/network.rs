use std::time::Duration;

use risuko_engine::config::{normalize_proxy_config, proxy_http_profile_is_explicit};
use risuko_engine::engine::options::{json_bool, EngineOptions};
use risuko_engine::engine::torrent::BtHealthSnapshot;
use risuko_http::{ClientBuilder, Method, Proxy, Url};
use serde_json::{json, Value};

use super::{kad, EngineSnapshot, HealthCheck, HealthFix};

const PROBE_URL: &str = "https://www.cloudflare.com/cdn-cgi/trace";
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);

pub(super) async fn checks(
    options: &EngineOptions,
    stored_proxy: Option<&Value>,
    is_slow: bool,
    snapshot: &EngineSnapshot,
) -> Vec<HealthCheck> {
    let ipv6 = if options.bt_listen_v6() {
        HealthCheck::ok("ipv6", "IPv6 listener enabled")
    } else {
        HealthCheck::skipped("ipv6", "IPv6 listener disabled")
    };
    let mut checks = vec![
        bt_listen_port(&options.bt_listen_ports(), snapshot.bt.as_ref()),
        dht_listen_port(
            options.dht_listen_port().map_or(0, u64::from),
            snapshot.bt.as_ref(),
        ),
        ipv6,
        kad::check(options, snapshot.kad.as_ref()),
    ];

    let option = |key: &str| options.get_str(key).unwrap_or("").trim();
    let http = http_proxy(options, stored_proxy);
    let p2p = (option("p2p-proxy"), option("p2p-no-proxy"));
    let udp = (option("p2p-udp-proxy"), option("p2p-udp-no-proxy"));
    let udp_check = async {
        if udp == p2p {
            return None;
        }
        Some(proxy_check(ProxyKind::P2pUdp, udp.0, udp.1, is_slow).await)
    };
    let (http, p2p, udp) = tokio::join!(
        proxy_check(ProxyKind::Http, &http.0, &http.1, is_slow),
        proxy_check(ProxyKind::P2p, p2p.0, p2p.1, is_slow),
        udp_check,
    );
    checks.push(http);
    checks.push(p2p);
    checks.extend(udp);
    checks
}

// Server and bypass of the proxy for downloads, the older options standing in until a profile is stated
fn http_proxy(options: &EngineOptions, stored: Option<&Value>) -> (String, String) {
    let normalized = stored.map(normalize_proxy_config).unwrap_or_default();
    let field = |name: &str| normalized.get("http").and_then(|http| http.get(name));
    let text = |name: &str| field(name).and_then(Value::as_str).unwrap_or("").trim();
    let option = |key: &str| options.get_str(key).unwrap_or("").trim();

    let (server, bypass) =
        if field("enable").and_then(json_bool) == Some(true) && !text("server").is_empty() {
            (text("server"), text("bypass"))
        } else if !stored.is_some_and(proxy_http_profile_is_explicit) {
            (option("all-proxy"), option("no-proxy"))
        } else {
            ("", "")
        };
    (server.to_string(), bypass.to_string())
}

fn bt_listen_port(ports: &[u16], bt: Option<&BtHealthSnapshot>) -> HealthCheck {
    const ID: &str = "listen-port";
    let advanced = || Some(HealthFix::open_pref("advanced"));
    let Some(&first) = ports.first() else {
        return HealthCheck::warn(ID, "BT listen port is not configured", advanced());
    };
    match bt.map(|bt| bt.listen_port).filter(|port| *port != 0) {
        Some(bound) if !ports.contains(&bound) => HealthCheck::warn(
            ID,
            format!(
                "BT is listening on port {bound} because the configured ports were unavailable"
            ),
            advanced(),
        ),
        Some(bound) => HealthCheck::ok(ID, format!("BT listen port: {bound}")),
        None => HealthCheck::skipped(
            ID,
            format!("BT listen port: {first} (BT session not started yet)"),
        ),
    }
}

fn dht_listen_port(configured: u64, bt: Option<&BtHealthSnapshot>) -> HealthCheck {
    const ID: &str = "dht-listen-port";
    let advanced = || Some(HealthFix::open_pref("advanced"));
    if !(1..=65535).contains(&configured) {
        return HealthCheck::warn(ID, "DHT listen port is not configured", advanced());
    }
    let Some(bt) = bt else {
        return HealthCheck::skipped(
            ID,
            format!("DHT listen port: {configured} (BT session not started yet)"),
        );
    };
    if !bt.dht_active {
        return HealthCheck::skipped(ID, "DHT disabled");
    }
    let check = match bt.dht_port {
        Some(bound) if u64::from(bound) == configured => {
            HealthCheck::ok(ID, format!("DHT listen port: {bound}"))
        }
        Some(bound) => HealthCheck::warn(
            ID,
            format!("DHT is listening on port {bound} because port {configured} was unavailable"),
            advanced(),
        ),
        None => HealthCheck::skipped(
            ID,
            "DHT is routed through the P2P proxy and has no local listen port",
        ),
    };
    check.with_details(json!({ "configured": configured, "bound": bt.dht_port }))
}

#[derive(Clone, Copy)]
enum ProxyKind {
    Http,
    P2p,
    P2pUdp,
}

impl ProxyKind {
    fn id(self) -> &'static str {
        match self {
            Self::Http => "proxy",
            Self::P2p => "p2p-proxy",
            Self::P2pUdp => "p2p-udp-proxy",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Http => "HTTP",
            Self::P2p => "P2P",
            Self::P2pUdp => "P2P UDP",
        }
    }
}

// A proxy address as it may be shown, without its user name and password
fn redacted(proxy: &str) -> String {
    let proxy = proxy.trim();
    if let Ok(mut url) = Url::parse(proxy) {
        let _ = url.set_username("");
        let _ = url.set_password(None);
        return url.to_string().trim_end_matches('/').to_string();
    }
    let invalid = || "<invalid proxy>".to_string();
    let Some((scheme, rest)) = proxy.split_once("://") else {
        return invalid();
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if host.is_empty() || scheme.is_empty() {
        return invalid();
    }
    format!("{}://{host}", scheme.to_ascii_lowercase())
}

async fn proxy_check(kind: ProxyKind, proxy: &str, bypass: &str, is_slow: bool) -> HealthCheck {
    let (id, label) = (kind.id(), kind.label());
    if proxy.is_empty() {
        return HealthCheck::skipped(id, format!("No {label} proxy configured"));
    }
    let shown = redacted(proxy);
    let check = match Proxy::all(proxy) {
        Err(_) => HealthCheck::fail(
            id,
            format!("{label} proxy URL is invalid ({shown})"),
            Some(HealthFix::open_pref("advanced")),
        ),
        Ok(route) if is_slow => probe(kind, route, &shown).await,
        Ok(_) if matches!(kind, ProxyKind::Http) => {
            HealthCheck::ok(id, format!("HTTP proxy configured ({shown})"))
        }
        Ok(_) => HealthCheck::ok(
            id,
            format!(
                "{label} proxy configured ({shown}); SOCKS5/SOCKS5H is required for UDP DHT, trackers, and uTP"
            ),
        ),
    };
    check.with_details(json!({
        "profile": label.to_ascii_lowercase(),
        "proxy": shown,
        "bypass": bypass,
    }))
}

async fn probe(kind: ProxyKind, route: Proxy, shown: &str) -> HealthCheck {
    let (id, label) = (kind.id(), kind.label());
    let advanced = Some(HealthFix::open_pref("advanced"));
    let Ok(client) = ClientBuilder::new()
        .proxy(route)
        .timeout(PROBE_TIMEOUT)
        .connect_timeout(PROBE_TIMEOUT)
        .build()
    else {
        let message = format!("{label} proxy client could not be initialized");
        return HealthCheck::fail(id, message, advanced);
    };
    let Ok(response) = client.request(Method::HEAD, PROBE_URL).send().await else {
        let message = format!("{label} proxy probe failed via {shown}");
        return HealthCheck::fail(id, message, advanced);
    };
    let status = response.status();
    let code = status.as_u16();
    if status.is_success() || status.is_redirection() {
        return HealthCheck::ok(
            id,
            format!("{label} proxy reachable ({shown}, HTTP {code})"),
        );
    }
    let message = format!("{label} proxy returned HTTP {code} for probe ({shown})");
    HealthCheck::warn(id, message, advanced)
}
