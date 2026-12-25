use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy)]
pub struct TrackerSourceOption {
    pub group: &'static str,
    pub label: &'static str,
    pub url: &'static str,
    pub cdn: bool,
}

pub const TRACKER_SOURCE_OPTIONS: &[TrackerSourceOption] = &[
    TrackerSourceOption {
        group: "ngosang/trackerslist",
        label: "trackers_best.txt",
        url: "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best.txt",
        cdn: false,
    },
    TrackerSourceOption {
        group: "ngosang/trackerslist",
        label: "trackers_best_ip.txt",
        url: "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best_ip.txt",
        cdn: false,
    },
    TrackerSourceOption {
        group: "ngosang/trackerslist",
        label: "trackers_all.txt",
        url: "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_all.txt",
        cdn: false,
    },
    TrackerSourceOption {
        group: "ngosang/trackerslist",
        label: "trackers_all_ip.txt",
        url: "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_all_ip.txt",
        cdn: false,
    },
    TrackerSourceOption {
        group: "ngosang/trackerslist",
        label: "trackers_best.txt",
        url: "https://cdn.jsdelivr.net/gh/ngosang/trackerslist/trackers_best.txt",
        cdn: true,
    },
    TrackerSourceOption {
        group: "ngosang/trackerslist",
        label: "trackers_best_ip.txt",
        url: "https://cdn.jsdelivr.net/gh/ngosang/trackerslist/trackers_best_ip.txt",
        cdn: true,
    },
    TrackerSourceOption {
        group: "ngosang/trackerslist",
        label: "trackers_all.txt",
        url: "https://cdn.jsdelivr.net/gh/ngosang/trackerslist/trackers_all.txt",
        cdn: true,
    },
    TrackerSourceOption {
        group: "ngosang/trackerslist",
        label: "trackers_all_ip.txt",
        url: "https://cdn.jsdelivr.net/gh/ngosang/trackerslist/trackers_all_ip.txt",
        cdn: true,
    },
    TrackerSourceOption {
        group: "XIU2/TrackersListCollection",
        label: "best.txt",
        url: "https://raw.githubusercontent.com/XIU2/TrackersListCollection/master/best.txt",
        cdn: false,
    },
    TrackerSourceOption {
        group: "XIU2/TrackersListCollection",
        label: "all.txt",
        url: "https://raw.githubusercontent.com/XIU2/TrackersListCollection/master/all.txt",
        cdn: false,
    },
    TrackerSourceOption {
        group: "XIU2/TrackersListCollection",
        label: "http.txt",
        url: "https://raw.githubusercontent.com/XIU2/TrackersListCollection/master/http.txt",
        cdn: false,
    },
    TrackerSourceOption {
        group: "XIU2/TrackersListCollection",
        label: "best.txt",
        url: "https://cdn.jsdelivr.net/gh/XIU2/TrackersListCollection/best.txt",
        cdn: true,
    },
    TrackerSourceOption {
        group: "XIU2/TrackersListCollection",
        label: "all.txt",
        url: "https://cdn.jsdelivr.net/gh/XIU2/TrackersListCollection/all.txt",
        cdn: true,
    },
    TrackerSourceOption {
        group: "XIU2/TrackersListCollection",
        label: "http.txt",
        url: "https://cdn.jsdelivr.net/gh/XIU2/TrackersListCollection/http.txt",
        cdn: true,
    },
];

pub const UA_PRESETS: &[(&str, &str)] = &[
    ("aria2", "aria2/1.36.0"),
    ("transmission", "Transmission/3.00"),
    (
        "chrome",
        "Mozilla/5.0 (iPhone; CPU iPhone OS 18_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.5 Mobile/15E148 Safari/604.1",
    ),
    (
        "firefox",
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:148.0) Gecko/20100101 Firefox/148.0",
    ),
    (
        "du",
        "netdisk;6.0.0.12;PC;PC-Windows;10.0.16299;WindowsBaiduYunGuanJia",
    ),
];

pub const DOH_PROVIDERS: &[(&str, &str, &str)] = &[
    (
        "cloudflare",
        "https://cloudflare-dns.com/dns-query",
        "1.1.1.1,1.0.0.1,2606:4700:4700::1111,2606:4700:4700::1001",
    ),
    (
        "google",
        "https://dns.google/dns-query",
        "8.8.8.8,8.8.4.4,2001:4860:4860::8888,2001:4860:4860::8844",
    ),
    (
        "quad9",
        "https://dns.quad9.net/dns-query",
        "9.9.9.9,149.112.112.112,2620:fe::fe,2620:fe::9",
    ),
    ("custom", "", ""),
];

// The address settings of a known provider
pub fn doh_server(provider: &str) -> Map<String, Value> {
    let known = DOH_PROVIDERS.iter().find(|(id, _, _)| *id == provider);
    let settings =
        known.map(|(_, url, addresses)| [("doh-url", url), ("doh-bootstrap", addresses)]);
    let settings = settings.into_iter().flatten();
    settings
        .map(|(key, value)| (key.to_string(), (*value).into()))
        .collect()
}

pub fn resolve_doh_provider(stored_provider: &str, stored_url: &str) -> &'static str {
    let provider = stored_provider.trim();
    let known = DOH_PROVIDERS
        .iter()
        .find(|(id, _, _)| *id == provider)
        .map(|(id, _, _)| *id);
    let url = stored_url.trim();
    if !url.is_empty() {
        for (id, preset_url, _) in DOH_PROVIDERS {
            if !preset_url.is_empty() && *preset_url == url {
                return id;
            }
        }
        return match known {
            Some(id) if id != "custom" => id,
            _ => "custom",
        };
    }
    known.unwrap_or("cloudflare")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_options_include_engine_defaults() {
        let defaults = risuko_engine::config::defaults::user_defaults();
        for source in defaults["tracker-source"].as_array().unwrap() {
            let url = source.as_str().unwrap();
            assert!(
                TRACKER_SOURCE_OPTIONS
                    .iter()
                    .any(|option| option.url == url),
                "default tracker source missing from TRACKER_SOURCE_OPTIONS: {url}"
            );
        }
    }
}
