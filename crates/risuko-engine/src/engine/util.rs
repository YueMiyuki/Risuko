use std::path::{Path, PathBuf};

pub(crate) use risuko_util::{now_ms, now_secs, safe_filename};

pub(crate) const ERROR_SNIPPET_BYTES: usize = 512;

pub(crate) const RESPONSE_BODY_LIMIT: usize = 64 * 1024;

pub(crate) async fn flush_file(path: &Path) -> std::io::Result<()> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || risuko_util::sync_path(&path))
        .await
        .map_err(std::io::Error::other)?
}

pub(crate) fn atomic_saturating_sub(counter: &std::sync::atomic::AtomicU64, amount: u64) {
    use std::sync::atomic::Ordering;
    counter.update(Ordering::Relaxed, Ordering::Relaxed, |current| {
        current.saturating_sub(amount)
    });
}

// The name itself, then name.1.ext, name.2.ext and so on
fn numbered_paths<'a>(dir: &'a Path, name: &'a str) -> impl Iterator<Item = PathBuf> + 'a {
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    std::iter::once(dir.join(name))
        .chain((1u32..).map(move |n| dir.join(format!("{stem}.{n}{ext}"))))
}

pub(crate) fn reserve_unique_path(dir: &Path, name: &str) -> Result<PathBuf, String> {
    for candidate in numbered_paths(dir, name) {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(_) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Failed to reserve output file: {e}")),
        }
    }
    Err("Failed to reserve output filename".to_string())
}

pub(crate) fn move_to_free_name(from: &Path, dir: &Path, name: &str) -> Result<PathBuf, String> {
    for candidate in numbered_paths(dir, name) {
        match risuko_util::rename_noreplace(from, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if risuko_util::is_taken(&e, &candidate) => {}
            // Not every file system can refuse to overwrite
            Err(_) => break,
        }
    }
    let target = reserve_unique_path(dir, name)?;
    std::fs::rename(from, &target).map_err(|e| {
        let _ = std::fs::remove_file(&target);
        format!("Failed to rename: {e}")
    })?;
    Ok(target)
}

pub(crate) fn is_cross_device_error(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::CrossesDevices
}

pub(crate) fn host_and_port(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub(crate) fn http_proxy_from_options(
    options: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<risuko_http::ProxyConnector>, String> {
    let server = options
        .get("all-proxy")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim();
    if server.is_empty() {
        return Ok(None);
    }
    let proxy = risuko_http::Proxy::all(server)
        .map_err(|error| format!("Invalid HTTP profile proxy: {error}"))?;
    let bypass = options
        .get("no-proxy")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    Ok(Some(
        risuko_http::ProxyConnector::from_proxy(proxy)
            .with_no_proxy(risuko_http::NoProxy::parse(bypass)),
    ))
}

// None when there is nothing to take out
pub(crate) fn link_without_login(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    // An ed2k link names no login, and an @ in it belongs to the file name
    if !trimmed.contains('@') || trimmed.starts_with("ed2k:") {
        return None;
    }
    if url::Url::parse(trimmed).is_ok() {
        return url_without_login(trimmed);
    }
    let start = trimmed.find("://").map_or(0, |i| i + 3);
    let rest = &trimmed[start..];
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let at = authority.rfind('@')?;
    Some(format!("{}{}", &trimmed[..start], &rest[at + 1..]))
}

pub(crate) fn url_without_login(raw: &str) -> Option<String> {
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

pub(crate) fn redact_url(raw: &str) -> String {
    let trimmed = raw.trim_start();
    if trimmed
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("ed2k:"))
    {
        return raw.to_string();
    }
    let Ok(url) = url::Url::parse(raw) else {
        return "<unparsable url>".to_string();
    };
    if url.scheme() == "magnet" {
        let mut hash = None;
        let mut trackers = 0usize;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "xt" if hash.is_none() => hash = Some(value.into_owned()),
                "tr" => trackers += 1,
                _ => {}
            }
        }
        return format!(
            "magnet:?xt={} ({trackers} trackers)",
            hash.unwrap_or_default()
        );
    }
    if url.cannot_be_a_base() {
        return format!("{}:<redacted>", url.scheme());
    }
    let mut out = format!("{}://{}", url.scheme(), url.host_str().unwrap_or_default());
    if let Some(port) = url.port() {
        out.push(':');
        out.push_str(&port.to_string());
    }
    out.push_str(url.path());
    if url.query().is_some_and(|query| !query.is_empty()) {
        out.push_str("?<redacted>");
    }
    out
}

pub(crate) fn redact_urls(raw: &[String]) -> Vec<String> {
    raw.iter().map(|uri| redact_url(uri)).collect()
}

#[cfg(test)]
mod tests {
    use super::{link_without_login, redact_url, redact_urls};

    #[test]
    fn an_at_sign_in_an_ed2k_name_is_not_a_login() {
        let link = "ed2k://|file|me@you.mkv|1|0123456789abcdef0123456789abcdef|/";
        assert_eq!(link_without_login(link), None);
        assert_eq!(
            link_without_login("http://u:p@[bad/x").as_deref(),
            Some("http://[bad/x")
        );
    }

    #[test]
    fn redact_url_strips_user_info_query_and_fragment() {
        assert_eq!(
            redact_url("https://user:secret@example.com:8443/a/b.zip?token=abc&x=1#frag"),
            "https://example.com:8443/a/b.zip?<redacted>"
        );
        assert_eq!(
            redact_url("ftp://anonymous:pw@ftp.example.org/pub/x"),
            "ftp://ftp.example.org/pub/x"
        );
    }

    #[test]
    fn redact_url_keeps_plain_urls() {
        assert_eq!(
            redact_url("http://example.com/file.iso"),
            "http://example.com/file.iso"
        );
        assert_eq!(redact_url("http://[::1]:8080/a?"), "http://[::1]:8080/a");
    }

    #[test]
    fn redact_url_reduces_magnet_links_to_hash_and_tracker_count() {
        let hash = "cab507494d02ebb1178b38f2e9d7be299c86b862";
        let magnet = format!(
            "magnet:?xt=urn:btih:{hash}&dn=Some+Name&tr=https%3A%2F%2Ft.example%2Fannounce%3Fpasskey%3Dsecret&tr=udp%3A%2F%2Fu.example%3A6969"
        );
        let redacted = redact_url(&magnet);
        assert_eq!(redacted, format!("magnet:?xt=urn:btih:{hash} (2 trackers)"));
        assert!(!redacted.contains("passkey"));
        assert!(!redacted.contains("secret"));
        assert!(!redacted.contains("Some"));
        assert_eq!(
            redact_url(&format!("magnet:?xt=urn:btih:{hash}")),
            format!("magnet:?xt=urn:btih:{hash} (0 trackers)")
        );
    }

    #[test]
    fn redact_url_leaves_ed2k_links_untouched() {
        let link = "ed2k://|file|name.bin|123|0123456789ABCDEF0123456789ABCDEF|/";
        assert_eq!(redact_url(link), link);
    }

    #[test]
    fn redact_url_reports_unparsable_input() {
        assert_eq!(redact_url("not a url"), "<unparsable url>");
        assert_eq!(redact_url(""), "<unparsable url>");
    }

    #[test]
    fn redact_urls_maps_every_entry() {
        let raw = vec![
            "https://u:p@a.example/x?t=1".to_string(),
            "http://b.example/y".to_string(),
        ];
        assert_eq!(
            redact_urls(&raw),
            vec![
                "https://a.example/x?<redacted>".to_string(),
                "http://b.example/y".to_string()
            ]
        );
    }
}
