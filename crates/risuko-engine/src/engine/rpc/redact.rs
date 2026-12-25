use serde_json::{Map, Value};

use crate::engine::ftp::is_pasted_private_key;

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

// None when there is nothing to take out
fn without_credentials(raw: &str) -> Option<String> {
    if !raw.contains('@') {
        return None;
    }
    let trimmed = raw.trim();
    if url::Url::parse(trimmed).is_ok() {
        return parsed_without_credentials(trimmed);
    }
    // An ed2k link names no login, and an @ in it belongs to the file name
    if trimmed.starts_with("ed2k:") {
        return None;
    }
    let start = trimmed.find("://").map_or(0, |i| i + 3);
    let rest = &trimmed[start..];
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let at = authority.rfind('@')?;
    Some(format!("{}{}", &trimmed[..start], &rest[at + 1..]))
}

// A proxy may be written without a scheme, and user:password@host then parses as a URL of scheme "user"
fn proxy_without_credentials(raw: &str) -> Option<String> {
    if raw.contains("://") {
        return without_credentials(raw);
    }
    let (_, host) = raw.trim().rsplit_once('@')?;
    Some(host.to_string())
}

fn parsed_without_credentials(raw: &str) -> Option<String> {
    if !raw.contains('@') {
        return None;
    }
    let mut url = url::Url::parse(raw.trim()).ok()?;
    if url.username().is_empty() && url.password().is_none() {
        return None;
    }
    let _ = url.set_username("");
    let _ = url.set_password(None);
    Some(url.to_string())
}

fn link(value: &mut Value) {
    if let Some(clean) = value.as_str().and_then(without_credentials) {
        *value = clean.into();
    }
}

// Every address in a task's status, files, links or servers
pub(super) fn task(mut value: Value) -> Value {
    scrub(&mut value);
    value
}

fn scrub(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(scrub),
        Value::Object(map) => scrub_fields(map),
        _ => {}
    }
}

fn scrub_fields(map: &mut Map<String, Value>) {
    for (key, value) in map.iter_mut() {
        match key.as_str() {
            "files" | "servers" | "mirrors" => scrub(value),
            "uris" => {
                for item in value.as_array_mut().into_iter().flatten() {
                    link(item);
                    scrub(item);
                }
            }
            "uri" | "currentUri" | "m3u8Link" => link(value),
            // A local file path only counts when it is a whole URL
            "path" => {
                if let Some(clean) = value.as_str().and_then(parsed_without_credentials) {
                    *value = clean.into();
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn credentials_leave_every_address_of_a_task() {
        let link = "https://alice:pw@files.example/a.bin";
        let shown = task(json!({
            "files": [{"path": "/dl/me@home.bin", "uris": [{"uri": link}]}],
            "mirrors": [{"uri": link}],
            "m3u8Link": link,
            "servers": [{"uri": link, "currentUri": link}],
        }));
        let text = shown.to_string();
        assert!(!text.contains("alice") && !text.contains("pw@"), "{text}");
        assert_eq!(shown["files"][0]["path"], "/dl/me@home.bin");
    }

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

    #[test]
    fn an_at_sign_in_an_ed2k_name_is_not_a_login() {
        let link = "ed2k://|file|me@you.mkv|1|0123456789abcdef0123456789abcdef|/";
        assert_eq!(without_credentials(link), None);
        assert_eq!(
            without_credentials("http://u:p@[bad/x").as_deref(),
            Some("http://[bad/x")
        );
    }
}
