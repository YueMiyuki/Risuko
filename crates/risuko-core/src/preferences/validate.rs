use serde_json::{Map, Value};

const OVERRIDES_MAX_KEYS: usize = 64;
const OVERRIDES_MAX_KEY_LENGTH: usize = 64;
const OVERRIDES_MAX_VALUE_LENGTH: usize = 2048;

pub fn is_port_value(value: &str) -> bool {
    let value = value.trim();
    value.bytes().all(|b| b.is_ascii_digit()) && value.parse::<u16>().is_ok_and(|p| p >= 1)
}

pub fn is_port_list(value: &str) -> bool {
    value
        .trim()
        .split(',')
        .all(|part| match part.split_once('-') {
            Some((low, high)) => {
                is_port_value(low)
                    && is_port_value(high)
                    && low.trim().parse::<u16>().ok() <= high.trim().parse().ok()
            }
            None => is_port_value(part),
        })
}

pub fn is_valid_doh_url(url: &str) -> bool {
    let url = url.trim();
    url.len() > 8 && url.as_bytes()[..8].eq_ignore_ascii_case(b"https://")
}

fn is_override_value(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(_) => true,
        Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
        Value::String(s) => s.len() <= OVERRIDES_MAX_VALUE_LENGTH,
        Value::Array(_) | Value::Object(_) => false,
    }
}

// Ports, secrets and whole features have their own settings, with their own checks
fn is_reserved_override(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    key.starts_with("rpc-")
        || key.starts_with("slsk-")
        || key.ends_with("-port")
        || key.ends_with("-secret")
}

// The accepted overrides and the names of those that were dropped
pub fn parse_and_validate_engine_overrides(
    raw: &str,
) -> Result<(Map<String, Value>, Vec<String>), &'static str> {
    const INVALID: &str = "preferences.engine-overrides-invalid";
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok((Map::new(), Vec::new()));
    }
    let mut overrides: Map<String, Value> = serde_json::from_str(raw).map_err(|_| INVALID)?;
    let dropped: Vec<String> = overrides
        .keys()
        .filter(|key| is_reserved_override(key))
        .cloned()
        .collect();
    overrides.retain(|key, _| !is_reserved_override(key));
    let is_too_large = overrides.len() > OVERRIDES_MAX_KEYS
        || overrides
            .iter()
            .any(|(key, value)| key.len() > OVERRIDES_MAX_KEY_LENGTH || !is_override_value(value));
    if is_too_large {
        return Err("preferences.engine-overrides-too-large");
    }
    Ok((overrides, dropped))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_ports_doh_and_engine_overrides() {
        assert!(is_port_value("6881"));
        assert!(!is_port_value("0"));
        assert!(!is_port_value("70000"));
        assert!(!is_port_value(""));
        assert!(is_port_list("6881-6999,51413"));
        assert!(!is_port_list("6999-6881"));
        assert!(!is_port_list("1-2-3"));
        assert!(!is_port_list(""));
        assert!(is_valid_doh_url("https://dns.example/dns-query"));
        assert!(!is_valid_doh_url("http://dns.example/dns-query"));

        let (kept, dropped) = parse_and_validate_engine_overrides(
            r#"{"rpc-secret":"x","listen-port":1,"slsk-enable":true,"slsk-server":"evil:2242","slsk-share-dirs":"/etc","max-tries":5}"#,
        )
        .unwrap();
        assert_eq!(dropped.len(), 5);
        assert_eq!(Value::Object(kept), json!({ "max-tries": 5 }));
    }
}
