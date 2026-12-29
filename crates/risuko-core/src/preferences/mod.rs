mod folders;
mod presets;
mod proxy;
mod trackers;
mod usenet;
mod validate;

use serde_json::{Map, Value};

pub use folders::*;
pub use presets::*;
pub use proxy::{p2p_profile_value, resolve_proxy_for_scope, P2P_RUNTIME_OPTION_KEYS};
pub use trackers::{
    merge_tracker_lists, reduce_tracker_string, TrackerCache, MAX_BT_TRACKER_LENGTH,
};
pub use usenet::*;
pub use validate::*;

pub const LIVE_TASK_OPTION_KEYS: &[&str] = &[
    "max-download-limit",
    "lowest-speed-limit",
    "lowest-speed-limit-timeout",
    "bt-tracker",
    "send-auth-to-all-mirrors",
];

pub fn new_uuid_v4() -> String {
    risuko_util::format_uuid_v4(rand::random())
}

pub fn random_secret_token() -> String {
    risuko_util::format_uuid_v4_simple(rand::random())
}

pub fn random_port_in_range(min: u16, max: u16) -> u16 {
    use rand::RngExt as _;
    rand::rng().random_range(min.min(max)..=min.max(max))
}

pub fn prepare_preference_patch(params: Value) -> Result<Value, String> {
    let mut patch = match params {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    if let Some(value) = patch.get("use-remote-file-time") {
        let is_on = risuko_engine::engine::options::json_bool(value).unwrap_or(false);
        patch.insert("remote-time".to_string(), is_on.into());
    }
    proxy::expand_proxy(&mut patch)?;
    Ok(Value::Object(patch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalizes_p2p_udp_override_bypass() {
        let prepared = prepare_preference_patch(json!({
            "proxy": {
                "p2p": {
                    "enable": true,
                    "server": "socks5://127.0.0.1:1080",
                    "bypass": "localhost, 10.0.0.0/8",
                    "udp": {
                        "server": "socks5://127.0.0.1:1081",
                        "bypass": "  192.168.0.0/16 ,  localhost  "
                    }
                }
            }
        }))
        .unwrap();
        assert_eq!(
            prepared["p2p-udp-no-proxy"].as_str(),
            Some("192.168.0.0/16,localhost")
        );
    }
}
