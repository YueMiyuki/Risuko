use std::time::Duration;

use risuko_engine::config::{normalize_proxy_config, proxy_http_profile_is_explicit};
use risuko_engine::engine::options::{json_bool, EngineOptions};
use risuko_engine::engine::torrent::BtHealthSnapshot;
use risuko_http::{ClientBuilder, Method, Proxy, Url};
use serde_json::{json, Value};

use super::{kad, EngineSnapshot, HealthCheck, HealthFix};
use crate::i18n::I18n;

const PROBE_URL: &str = "https://www.cloudflare.com/cdn-cgi/trace";
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);

pub(super) async fn checks(
    options: &EngineOptions,
    stored_proxy: Option<&Value>,
    is_slow: bool,
    snapshot: &EngineSnapshot,
    t: &I18n,
) -> Vec<HealthCheck> {
    let ipv6 = if options.bt_listen_v6() {
        HealthCheck::ok("ipv6", t.t("health.results.ipv6-on"))
    } else {
        HealthCheck::skipped("ipv6", t.t("health.results.ipv6-off"))
    };
    let mut checks = vec![
        bt_listen_port(&options.bt_listen_ports(), snapshot.bt.as_ref(), t),
        dht_listen_port(
            options.dht_listen_port().map_or(0, u64::from),
            snapshot.bt.as_ref(),
            t,
        ),
        ipv6,
        kad::check(options, snapshot.kad.as_ref(), t),
    ];

    let option = |key: &str| options.get_str(key).unwrap_or("").trim();
    let http = http_proxy(options, stored_proxy);
    let p2p = (option("p2p-proxy"), option("p2p-no-proxy"));
    let udp = (option("p2p-udp-proxy"), option("p2p-udp-no-proxy"));
    let udp_check = async {
        if udp == p2p {
            return None;
        }
        Some(proxy_check(ProxyKind::P2pUdp, udp, is_slow, t).await)
    };
    let (http, p2p, udp) = tokio::join!(
        proxy_check(ProxyKind::Http, (&http.0, &http.1), is_slow, t),
        proxy_check(ProxyKind::P2p, p2p, is_slow, t),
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

fn bt_listen_port(ports: &[u16], bt: Option<&BtHealthSnapshot>, t: &I18n) -> HealthCheck {
    const ID: &str = "listen-port";
    let advanced = || Some(HealthFix::open_pref("advanced"));
    let Some(&first) = ports.first() else {
        return HealthCheck::warn(ID, t.t("health.results.bt-port-unset"), advanced());
    };
    let bound = bt.map(|bt| bt.listen_port).filter(|port| *port != 0);
    let port = bound.unwrap_or(first).to_string();
    let port = [("port", port.as_str())];
    match bound {
        Some(bound) if !ports.contains(&bound) => {
            let message = t.t_args("health.results.bt-port-other", &port);
            HealthCheck::warn(ID, message, advanced())
        }
        Some(_) => HealthCheck::ok(ID, t.t_args("health.results.bt-port", &port)),
        None => HealthCheck::skipped(ID, t.t_args("health.results.bt-port-later", &port)),
    }
}

fn dht_listen_port(configured: u64, bt: Option<&BtHealthSnapshot>, t: &I18n) -> HealthCheck {
    const ID: &str = "dht-listen-port";
    let advanced = || Some(HealthFix::open_pref("advanced"));
    if !(1..=65535).contains(&configured) {
        return HealthCheck::warn(ID, t.t("health.results.dht-port-unset"), advanced());
    }
    let wanted = configured.to_string();
    let Some(bt) = bt else {
        let message = t.t_args("health.results.dht-port-later", &[("port", &wanted)]);
        return HealthCheck::skipped(ID, message);
    };
    if !bt.dht_active {
        return HealthCheck::skipped(ID, t.t("health.results.dht-off"));
    }
    let check = match bt.dht_port {
        Some(bound) if u64::from(bound) == configured => {
            let message = t.t_args("health.results.dht-port", &[("port", &wanted)]);
            HealthCheck::ok(ID, message)
        }
        Some(bound) => {
            let args = [("port", bound.to_string()), ("wanted", wanted)];
            let args = args.each_ref().map(|(name, value)| (*name, value.as_str()));
            let message = t.t_args("health.results.dht-port-other", &args);
            HealthCheck::warn(ID, message, advanced())
        }
        None => HealthCheck::skipped(ID, t.t("health.results.dht-proxy")),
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
    let invalid = || "…".to_string();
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

async fn proxy_check(
    kind: ProxyKind,
    (proxy, bypass): (&str, &str),
    is_slow: bool,
    t: &I18n,
) -> HealthCheck {
    let (id, label) = (kind.id(), kind.label());
    let shown = redacted(proxy);
    let args = [("kind", label), ("address", shown.as_str())];
    if proxy.is_empty() {
        return HealthCheck::skipped(id, t.t_args("health.results.proxy-none", &args));
    }
    let check = match Proxy::all(proxy) {
        Err(_) => {
            let message = t.t_args("health.results.proxy-invalid", &args);
            HealthCheck::fail(id, message, Some(HealthFix::open_pref("advanced")))
        }
        Ok(route) if is_slow => probe(kind, route, &shown, t).await,
        Ok(_) if matches!(kind, ProxyKind::Http) => {
            HealthCheck::ok(id, t.t_args("health.results.proxy-set", &args))
        }
        Ok(_) => HealthCheck::ok(id, t.t_args("health.results.proxy-set-p2p", &args)),
    };
    check.with_details(json!({
        "profile": label.to_ascii_lowercase(),
        "proxy": shown,
        "bypass": bypass,
    }))
}

async fn probe(kind: ProxyKind, route: Proxy, shown: &str, t: &I18n) -> HealthCheck {
    let id = kind.id();
    let advanced = Some(HealthFix::open_pref("advanced"));
    let say = |key: &str, code: &str| {
        let args = [("kind", kind.label()), ("address", shown), ("code", code)];
        t.t_args(key, &args)
    };
    let Ok(client) = ClientBuilder::new()
        .proxy(route)
        .timeout(PROBE_TIMEOUT)
        .connect_timeout(PROBE_TIMEOUT)
        .build()
    else {
        return HealthCheck::fail(id, say("health.results.proxy-broken", ""), advanced);
    };
    let Ok(response) = client.request(Method::HEAD, PROBE_URL).send().await else {
        return HealthCheck::fail(id, say("health.results.proxy-silent", ""), advanced);
    };
    let status = response.status();
    if status.is_success() || status.is_redirection() {
        return HealthCheck::ok(id, say("health.results.proxy-works", ""));
    }
    let code = status.as_u16().to_string();
    HealthCheck::warn(id, say("health.results.proxy-refused", &code), advanced)
}
