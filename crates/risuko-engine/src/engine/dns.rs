use std::net::IpAddr;
use std::sync::Mutex;

use serde_json::{Map, Value};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DohSettings {
    pub enabled: bool,
    pub url: String,
    pub bootstrap: Vec<IpAddr>,
    pub fallback: bool,
}

impl DohSettings {
    pub fn from_options(opts: &Map<String, Value>) -> Self {
        let enabled =
            crate::config::parse_keep_seeding_option(opts.get("doh-enable")).unwrap_or(false);
        let url = opts
            .get("doh-url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let bootstrap = opts
            .get("doh-bootstrap")
            .and_then(|v| v.as_str())
            .map(parse_bootstrap)
            .unwrap_or_default();
        let fallback =
            crate::config::parse_keep_seeding_option(opts.get("doh-fallback")).unwrap_or(true);
        Self {
            enabled,
            url,
            bootstrap,
            fallback,
        }
    }

    fn is_active(&self) -> bool {
        self.enabled && !self.url.is_empty()
    }
}

fn parse_bootstrap(s: &str) -> Vec<IpAddr> {
    s.split([',', ' ', '\t', '\r', '\n'])
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .filter_map(|p| p.parse::<IpAddr>().ok())
        .collect()
}

static APPLIED: Mutex<Option<DohSettings>> = Mutex::new(None);

fn redacted_url_host(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
        .unwrap_or_else(|| "<invalid-url>".to_string())
}

struct FailClosedResolver {
    reason: &'static str,
}

impl risuko_http::Resolve for FailClosedResolver {
    fn resolve(&self, _host: &str) -> risuko_http::Resolving {
        let reason = self.reason;
        Box::pin(async move { Err(risuko_http::Error::Connect(reason.into())) })
    }
}

pub fn apply_settings(settings: &DohSettings) {
    apply_settings_with(&APPLIED, settings, risuko_http::set_global_resolver);
}

fn apply_settings_with(
    slot: &Mutex<Option<DohSettings>>,
    settings: &DohSettings,
    set_resolver: impl FnOnce(Option<std::sync::Arc<dyn risuko_http::Resolve>>),
) {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());

    if guard.as_ref() == Some(settings) {
        return;
    }

    if settings.is_active() {
        let cfg = risuko_http::DohConfig {
            url: settings.url.clone(),
            bootstrap: settings.bootstrap.clone(),
            fallback: settings.fallback,
        };
        match risuko_http::DohResolver::new(cfg) {
            Ok(resolver) => {
                set_resolver(Some(std::sync::Arc::new(resolver)));
                tracing::info!(
                    "DoH enabled: endpoint={} bootstrap={} fallback={}",
                    redacted_url_host(&settings.url),
                    settings.bootstrap.len(),
                    settings.fallback,
                );
            }
            Err(e) => {
                if !settings.fallback {
                    set_resolver(Some(std::sync::Arc::new(FailClosedResolver {
                        reason: "DoH is enabled without fallback, but endpoint URL is invalid",
                    })));
                    tracing::error!(
                        "DoH config invalid ({}) with fallback disabled; blocking plaintext DNS",
                        e
                    );
                } else if guard
                    .as_ref()
                    .is_some_and(|prev| prev.enabled && !prev.fallback)
                {
                    set_resolver(None);
                    tracing::warn!(
                        "DoH config invalid ({}); fallback enabled, reverting to system DNS",
                        e
                    );
                } else {
                    tracing::warn!("DoH config invalid ({}); leaving DNS resolver unchanged", e);
                    return;
                }
            }
        }
    } else if settings.enabled && !settings.fallback {
        set_resolver(Some(std::sync::Arc::new(FailClosedResolver {
            reason: "DoH is enabled without fallback, but no endpoint URL is configured",
        })));
        tracing::error!(
            "DoH enabled without endpoint URL and fallback disabled; blocking plaintext DNS"
        );
    } else {
        set_resolver(None);
        if settings.enabled {
            tracing::warn!("DoH enabled but no endpoint URL set; using system DNS");
        } else {
            tracing::info!("DoH disabled: using system DNS");
        }
    }

    *guard = Some(settings.clone());
}

pub fn apply_from_options(opts: &Map<String, Value>) {
    apply_settings(&DohSettings::from_options(opts));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_bootstrap_mixed_separators() {
        let ips = parse_bootstrap("1.1.1.1, 2606:4700:4700::1111\n8.8.8.8");
        assert_eq!(ips.len(), 3);
        assert!(ips.contains(&"1.1.1.1".parse().unwrap()));
        assert!(ips.contains(&"8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn parse_bootstrap_skips_garbage() {
        let ips = parse_bootstrap("1.1.1.1, not-an-ip, 9.9.9.9");
        assert_eq!(ips.len(), 2);
    }

    #[test]
    fn settings_defaults() {
        let s = DohSettings::from_options(&Map::new());
        assert!(!s.enabled);
        assert!(s.fallback);
        assert!(!s.is_active());
    }

    #[test]
    fn settings_from_options() {
        let opts = json!({
            "doh-enable": true,
            "doh-url": "  https://cloudflare-dns.com/dns-query  ",
            "doh-bootstrap": "1.1.1.1, 1.0.0.1",
            "doh-fallback": false
        });
        let s = DohSettings::from_options(opts.as_object().unwrap());
        assert!(s.enabled);
        assert_eq!(s.url, "https://cloudflare-dns.com/dns-query");
        assert_eq!(s.bootstrap.len(), 2);
        assert!(!s.fallback);
        assert!(s.is_active());
    }

    #[test]
    fn settings_enabled_without_url_is_inactive() {
        let opts = json!({ "doh-enable": true, "doh-url": "" });
        let s = DohSettings::from_options(opts.as_object().unwrap());
        assert!(s.enabled);
        assert!(!s.is_active());
    }

    #[tokio::test]
    async fn fail_closed_invalid_url_blocks_dns() {
        let slot = Mutex::new(None);
        let mut installed: Option<Option<std::sync::Arc<dyn risuko_http::Resolve>>> = None;
        let settings = DohSettings {
            enabled: true,
            url: "http://plaintext.example/dns-query".into(),
            bootstrap: Vec::new(),
            fallback: false,
        };
        apply_settings_with(&slot, &settings, |r| installed = Some(r));
        let resolver = installed
            .expect("resolver update")
            .expect("fail-closed resolver");
        let err = resolver.resolve("example.com").await.err().expect("error");
        assert!(err.to_string().contains("endpoint URL is invalid"), "{err}");
        assert_eq!(*slot.lock().unwrap(), Some(settings));
    }

    #[tokio::test]
    async fn fail_closed_empty_url_blocks_dns() {
        let slot = Mutex::new(None);
        let mut installed: Option<Option<std::sync::Arc<dyn risuko_http::Resolve>>> = None;
        let settings = DohSettings {
            enabled: true,
            url: String::new(),
            bootstrap: Vec::new(),
            fallback: false,
        };
        apply_settings_with(&slot, &settings, |r| installed = Some(r));
        let resolver = installed
            .expect("resolver update")
            .expect("fail-closed resolver");
        let err = resolver.resolve("example.com").await.err().expect("error");
        assert!(
            err.to_string().contains("no endpoint URL is configured"),
            "{err}"
        );
        assert_eq!(*slot.lock().unwrap(), Some(settings));
    }

    #[test]
    fn switching_fallback_from_false_to_true_clears_fail_closed_resolver() {
        let slot = Mutex::new(None);
        let fail_closed = DohSettings {
            enabled: true,
            url: "http://plaintext.example/dns-query".into(),
            bootstrap: Vec::new(),
            fallback: false,
        };
        let mut installed = None;
        apply_settings_with(&slot, &fail_closed, |r| installed = Some(r));
        assert!(installed.unwrap().is_some());

        let with_fallback = DohSettings {
            fallback: true,
            ..fail_closed
        };
        let mut cleared = None;
        apply_settings_with(&slot, &with_fallback, |r| cleared = Some(r));
        assert!(
            matches!(cleared, Some(None)),
            "expected global resolver to be cleared back to system DNS"
        );
        assert_eq!(*slot.lock().unwrap(), Some(with_fallback));
    }
}
