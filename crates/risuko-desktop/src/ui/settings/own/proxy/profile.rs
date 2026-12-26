use risuko_engine::config::normalize_proxy_config;
use risuko_http::{NoProxy, Proxy};
use serde_json::{json, Value};

pub const SCOPES: [&str; 3] = ["download", "update-app", "update-trackers"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Http {
    pub is_on: bool,
    pub server: String,
    pub bypass: String,
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct P2p {
    pub is_on: bool,
    pub server: String,
    pub bypass: String,
    pub udp_server: String,
    pub udp_bypass: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub http: Http,
    pub p2p: P2p,
}

impl P2p {
    // What peer connections really use, as the engine reads it
    pub fn route(&self) -> [&str; 4] {
        if !self.is_on {
            return [""; 4];
        }
        let bypass = if self.server.is_empty() {
            ""
        } else {
            &self.bypass
        };
        if self.udp_server.is_empty() {
            [&self.server, bypass, &self.server, bypass]
        } else {
            [&self.server, bypass, &self.udp_server, &self.udp_bypass]
        }
    }
}

impl Profile {
    pub fn read(all: &Value) -> Self {
        let stored = normalize_proxy_config(&all["proxy"]);
        let text = |value: &Value| value.as_str().unwrap_or_default().trim().to_string();
        let flag = |value: &Value| value.as_bool().unwrap_or_default();
        let (http, p2p) = (&stored["http"], &stored["p2p"]);
        let mut profile = Self {
            http: Http {
                is_on: flag(&http["enable"]),
                server: text(&http["server"]),
                bypass: text(&http["bypass"]),
                scopes: http["scope"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(text)
                    .collect(),
            },
            p2p: P2p {
                is_on: flag(&p2p["enable"]),
                server: text(&p2p["server"]),
                bypass: text(&p2p["bypass"]),
                udp_server: text(&p2p["udp"]["server"]),
                udp_bypass: text(&p2p["udp"]["bypass"]),
            },
        };
        profile.read_older(all);
        profile
    }

    // Older versions kept the proxy in flat keys
    fn read_older(&mut self, all: &Value) {
        let old = |key: &str| all[key].as_str().unwrap_or_default().trim().to_string();
        let http = &mut self.http;
        if !http.is_on && http.server.is_empty() && http.bypass.is_empty() {
            let server = old("all-proxy");
            let is_on = all["enable-proxy"].as_bool();
            if !server.is_empty() {
                http.is_on = is_on.unwrap_or(true);
                http.bypass = NoProxy::normalize(old("no-proxy"));
                http.scopes = vec![SCOPES[0].to_string()];
                http.server = server;
            }
        }
        let p2p = &mut self.p2p;
        let is_empty = [&p2p.server, &p2p.bypass, &p2p.udp_server, &p2p.udp_bypass]
            .into_iter()
            .all(String::is_empty);
        let (server, udp_server) = (old("p2p-proxy"), old("p2p-udp-proxy"));
        if !p2p.is_on && is_empty && !(server.is_empty() && udp_server.is_empty()) {
            p2p.is_on = true;
            p2p.bypass = NoProxy::normalize(old("p2p-no-proxy"));
            p2p.udp_bypass = NoProxy::normalize(old("p2p-udp-no-proxy"));
            // The engine writes the TCP route into the UDP keys when there is no override
            if udp_server == server {
                p2p.udp_bypass.clear();
            } else {
                p2p.udp_server = udp_server;
            }
            p2p.server = server;
        }
    }

    pub fn to_value(&self, is_p2p_changed: bool) -> Value {
        let (http, p2p) = (&self.http, &self.p2p);
        let mut value = json!({
            "http": {
                "enable": http.is_on,
                "server": http.server,
                "bypass": http.bypass,
                "scope": http.scopes,
            },
            "p2p": {
                "enable": p2p.is_on,
                "server": p2p.server,
                "bypass": p2p.bypass,
                "udp": { "server": p2p.udp_server, "bypass": p2p.udp_bypass },
            },
        });
        // Without this the core leaves the old P2P route alone once the profile is empty
        if is_p2p_changed {
            value["p2p-profile-explicit"] = Value::Bool(true);
        }
        value
    }
}

pub fn is_address(text: &str) -> bool {
    text.is_empty() || Proxy::all(text).is_ok()
}

// The address with its password covered, if it has one
pub fn covered(address: &str) -> Option<String> {
    let rest = address.split_once("://").map_or(address, |(_, rest)| rest);
    let scheme = &address[..address.len() - rest.len()];
    let (login, host) = rest.rsplit_once('@')?;
    let (user, password) = login.split_once(':')?;
    (!password.is_empty()).then(|| format!("{scheme}{user}:•••@{host}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_flat_keys_are_read_until_a_profile_is_saved() {
        let older = json!({
            "all-proxy": "http://old:8080",
            "no-proxy": "localhost",
            "p2p-proxy": "socks5://peer:1080",
            "p2p-udp-proxy": "socks5://peer:1080",
        });
        let profile = Profile::read(&older);
        assert!(profile.http.is_on && profile.p2p.is_on);
        assert_eq!(profile.http.server, "http://old:8080");
        assert_eq!(profile.http.scopes, ["download"]);
        assert_eq!(profile.p2p.udp_server, "");

        let newer = json!({ "proxy": profile.to_value(false), "all-proxy": "http://stale:1" });
        assert_eq!(Profile::read(&newer), profile);
    }

    #[test]
    fn a_password_is_covered_and_a_bad_address_refused() {
        assert_eq!(
            covered("socks5://me:s@cret@host:1").as_deref(),
            Some("socks5://me:•••@host:1")
        );
        assert_eq!(
            covered("me:secret@host:1").as_deref(),
            Some("me:•••@host:1")
        );
        assert_eq!(covered("http://host:8080"), None);
        assert!(is_address("socks5h://127.0.0.1:1080"));
        assert!(!is_address("127.0.0.1:1080"));
        assert!(!is_address("https://proxy:1"));
    }
}
