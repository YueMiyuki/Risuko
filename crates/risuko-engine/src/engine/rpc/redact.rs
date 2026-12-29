use serde_json::Value;

use crate::engine::ftp::is_pasted_private_key;
use crate::engine::util::link_without_login;

const MASK: &str = "********";
pub(super) const SECRET_OPTIONS: [&str; 7] = [
    "ftp-passwd",
    "sftp-passwd",
    "sftp-private-key",
    "sftp-private-key-passphrase",
    "pbh-rpc-secret",
    "rpc-secret",
    "cookie",
];

// A client that writes back what it read must not replace the secret with the mask
pub(super) fn is_masked_secret(key: &str, value: &Value) -> bool {
    SECRET_OPTIONS.contains(&key) && value.as_str() == Some(MASK)
}

pub(super) fn options(mut options: Value) -> Value {
    let Value::Object(map) = &mut options else {
        return options;
    };
    for key in SECRET_OPTIONS {
        let Some(value) = map.get_mut(key) else {
            continue;
        };
        let is_secret = match value {
            Value::String(text) if key == "sftp-private-key" => is_pasted_private_key(text),
            Value::String(text) => !text.is_empty(),
            _ => true,
        };
        if is_secret {
            *value = MASK.into();
        }
    }
    if let Some(header) = map.get_mut("header") {
        headers(header);
    }
    for (key, value) in map.iter_mut() {
        let key = key.to_ascii_lowercase();
        if key == "proxy" || key.ends_with("-proxy") {
            proxy(value);
        }
    }
    options
}

fn header_line(line: &str) -> String {
    match line.split_once(':') {
        Some((name, _))
            if ["authorization", "proxy-authorization", "cookie"]
                .iter()
                .any(|secret| name.trim().eq_ignore_ascii_case(secret)) =>
        {
            format!("{}: {MASK}", name.trim())
        }
        _ => line.to_string(),
    }
}

fn headers(value: &mut Value) {
    match value {
        Value::String(text) => {
            *text = text.lines().map(header_line).collect::<Vec<_>>().join("\n");
        }
        Value::Array(items) => {
            for item in items {
                if let Value::String(line) = item {
                    *line = header_line(line);
                }
            }
        }
        _ => {}
    }
}

fn proxy(value: &mut Value) {
    match value {
        Value::String(text) => {
            if let Some(clean) = proxy_without_credentials(text) {
                *text = clean;
            }
        }
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                let key = key.to_ascii_lowercase();
                if key == "server" || key.contains("proxy") || value.is_object() {
                    proxy(value);
                }
            }
        }
        _ => {}
    }
}

// A proxy may be written without a scheme, and user:password@host then parses as a URL of scheme "user"
fn proxy_without_credentials(raw: &str) -> Option<String> {
    if raw.contains("://") {
        return link_without_login(raw);
    }
    let (_, host) = raw.trim().rsplit_once('@')?;
    Some(host.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_proxy_without_a_scheme_loses_its_login() {
        let shown = options(json!({
            "all-proxy": "alice:p@ss@proxy.example:8080",
            "p2p-proxy": "socks5://bob:pw@proxy.example:1080",
            "no-proxy": "localhost,127.0.0.1",
        }));
        assert_eq!(shown["all-proxy"], "proxy.example:8080");
        assert_eq!(shown["p2p-proxy"], "socks5://proxy.example:1080");
        assert_eq!(shown["no-proxy"], "localhost,127.0.0.1");
    }
}
