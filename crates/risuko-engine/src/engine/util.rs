use risuko_util::rename::NoReplace;
pub(crate) use risuko_util::{now_ms, now_secs, safe_filename};

pub(crate) const ERROR_SNIPPET_BYTES: usize = 512;

pub(crate) const RESPONSE_BODY_LIMIT: usize = 64 * 1024;

pub(crate) fn atomic_saturating_sub(counter: &std::sync::atomic::AtomicU64, amount: u64) {
    use std::sync::atomic::Ordering;
    let mut current = counter.load(Ordering::Relaxed);
    while let Err(actual) = counter.compare_exchange_weak(
        current,
        current.saturating_sub(amount),
        Ordering::Relaxed,
        Ordering::Relaxed,
    ) {
        current = actual;
    }
}

fn numbered_paths<'a>(
    dir: &'a std::path::Path,
    name: &'a str,
) -> impl Iterator<Item = std::path::PathBuf> + 'a {
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    };
    (0u32..).map(move |n| match n {
        0 => dir.join(name),
        n => dir.join(format!("{stem}.{n}{ext}")),
    })
}

fn reserve_unique_path(dir: &std::path::Path, name: &str) -> Result<std::path::PathBuf, String> {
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

// An app on Android is killed over a system call its sandbox does not list, and the one behind this rename is not known to be listed on every version
fn rename_noreplace(from: &std::path::Path, to: &std::path::Path) -> NoReplace {
    if cfg!(target_os = "android") {
        return NoReplace::Unsupported;
    }
    risuko_util::rename::rename_noreplace(from, to).unwrap_or(NoReplace::Unsupported)
}

// The rename itself refuses a name that is taken. A name taken first with an empty file would keep that file if the engine were killed before the rename
fn renamed_unless_taken(
    from: &std::path::Path,
    dir: &std::path::Path,
    name: &str,
) -> Option<std::path::PathBuf> {
    for candidate in numbered_paths(dir, name) {
        match rename_noreplace(from, &candidate) {
            NoReplace::Renamed => return Some(candidate),
            NoReplace::Exists => {}
            NoReplace::Unsupported => return None,
        }
    }
    None
}

pub(crate) fn rename_to_free_name(from: &std::path::Path, to: &std::path::Path) -> bool {
    match rename_noreplace(from, to) {
        NoReplace::Renamed => true,
        NoReplace::Exists => false,
        NoReplace::Unsupported => linked_unless_taken(from, to),
    }
}

// A second name for the file is refused where the name is taken, as a plain rename is not, so where a second name is not to be had the file stays under its first
fn linked_unless_taken(from: &std::path::Path, to: &std::path::Path) -> bool {
    use super::rpc_paths::file_identity;
    if std::fs::hard_link(from, to).is_err() {
        return false;
    }
    if std::fs::remove_file(from).is_ok() {
        return true;
    }
    // The file is not left under both names, and the second is taken back only while it is still this file's
    if file_identity(to).is_some_and(|linked| file_identity(from) == Some(linked)) {
        let _ = std::fs::remove_file(to);
    }
    false
}

pub(crate) fn rename_to_unique_path(
    from: &std::path::Path,
    dir: &std::path::Path,
    name: &str,
) -> Result<std::path::PathBuf, String> {
    if let Some(renamed) = renamed_unless_taken(from, dir, name) {
        return Ok(renamed);
    }
    // Not every filesystem renames that way, nor is Android asked to. There the name is taken first, and a kill before the rename leaves it as an empty file
    let reserved = reserve_unique_path(dir, name)?;
    if let Err(e) = std::fs::rename(from, &reserved) {
        let _ = std::fs::remove_file(&reserved);
        return Err(format!("Failed to rename: {e}"));
    }
    Ok(reserved)
}

pub(crate) fn is_cross_device_error(e: &std::io::Error) -> bool {
    if e.kind() == std::io::ErrorKind::CrossesDevices {
        return true;
    }
    match e.raw_os_error() {
        #[cfg(unix)]
        Some(18) => true,
        #[cfg(windows)]
        Some(17) => true,
        _ => false,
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
    use super::{redact_url, redact_urls, rename_to_free_name, rename_to_unique_path};

    #[test]
    fn a_file_is_not_renamed_to_a_name_that_is_taken() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("staged"), dir.path().join("a.bin.part"));
        std::fs::write(&from, b"ours").unwrap();
        std::fs::write(&to, b"theirs").unwrap();
        assert!(!rename_to_free_name(&from, &to));
        assert_eq!(std::fs::read(&to).unwrap(), b"theirs");
        assert_eq!(std::fs::read(&from).unwrap(), b"ours");

        std::fs::remove_file(&to).unwrap();
        assert!(rename_to_free_name(&from, &to));
        assert_eq!(std::fs::read(&to).unwrap(), b"ours");
        assert!(!from.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_file_takes_a_second_name_only_where_nothing_has_it() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("staged"), dir.path().join("a.bin.part"));
        std::fs::write(&from, b"ours").unwrap();
        std::os::unix::fs::symlink(dir.path().join("nowhere"), &to).unwrap();
        assert!(!to.exists(), "nothing is found through the name");
        assert!(!super::linked_unless_taken(&from, &to));
        assert!(to.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(&from).unwrap(), b"ours");

        std::fs::remove_file(&to).unwrap();
        assert!(super::linked_unless_taken(&from, &to));
        assert_eq!(std::fs::read(&to).unwrap(), b"ours");
        assert!(!from.exists());

        let (folder, moved) = (dir.path().join("folder"), dir.path().join("moved"));
        std::fs::create_dir(&folder).unwrap();
        assert!(!super::linked_unless_taken(&folder, &moved));
        assert!(
            folder.is_dir() && !moved.exists(),
            "not renamed after a look"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_give_up_its_first_name_does_not_keep_a_second() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let held = dir.path().join("held");
        std::fs::create_dir(&held).unwrap();
        let (from, to) = (held.join("staged"), dir.path().join("a.bin.part"));
        std::fs::write(&from, b"ours").unwrap();

        std::fs::set_permissions(&held, std::fs::Permissions::from_mode(0o555)).unwrap();
        let moved = super::linked_unless_taken(&from, &to);
        std::fs::set_permissions(&held, std::fs::Permissions::from_mode(0o755)).unwrap();
        if moved {
            return;
        }
        assert_eq!(std::fs::read(&from).unwrap(), b"ours");
        assert!(!to.exists());
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn a_finished_file_takes_its_name_in_one_step() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path();
        std::fs::write(dir_path.join("a.bin"), b"theirs").unwrap();
        let part = dir_path.join("a.bin.part");
        std::fs::write(&part, b"ours").unwrap();

        let renamed = super::renamed_unless_taken(&part, dir_path, "a.bin");
        assert_eq!(renamed, Some(dir_path.join("a.1.bin")));
        assert_eq!(std::fs::read(dir_path.join("a.bin")).unwrap(), b"theirs");
        assert_eq!(std::fs::read(dir_path.join("a.1.bin")).unwrap(), b"ours");
    }

    #[test]
    fn a_finished_file_takes_a_name_nothing_has() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path();
        std::fs::write(dir_path.join("a.bin"), b"theirs").unwrap();
        let part = dir_path.join("a.bin.part");
        std::fs::write(&part, b"ours").unwrap();

        let renamed = rename_to_unique_path(&part, dir_path, "a.bin");
        assert_eq!(renamed, Ok(dir_path.join("a.1.bin")));
        assert_eq!(std::fs::read(dir_path.join("a.bin")).unwrap(), b"theirs");
        assert_eq!(std::fs::read(dir_path.join("a.1.bin")).unwrap(), b"ours");
        assert!(!part.exists());

        assert!(rename_to_unique_path(&part, dir_path, "a.bin").is_err());
        let left = std::fs::read_dir(dir_path).unwrap().count();
        assert_eq!(left, 2, "a file that is gone leaves nothing in its name");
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
