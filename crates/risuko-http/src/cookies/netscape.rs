use std::io::{BufRead, BufReader, Read};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{StoredCookie, MAX_LIFETIME_SECS};

pub(super) fn parse(reader: impl Read, now: SystemTime) -> std::io::Result<Vec<StoredCookie>> {
    let mut cookies = Vec::new();
    for line in BufReader::new(reader).lines() {
        // Not a full trim: an empty value leaves the line ending in a tab
        let line = line?;
        let line = line.trim_start().trim_end_matches(['\r', ' ']);
        let Some(line) = line
            .strip_prefix("#HttpOnly_")
            .or_else(|| line.strip_prefix("# HttpOnly_"))
            .or_else(|| (!line.starts_with('#')).then_some(line))
        else {
            continue;
        };
        let mut columns = line.split('\t');
        let fields: [Option<&str>; 7] = std::array::from_fn(|_| columns.next());
        let [Some(domain), Some(subdomains), Some(path), Some(secure), Some(expires), Some(name), Some(value)] =
            fields
        else {
            if line.contains('\t') {
                let count = line.matches('\t').count() + 1;
                tracing::warn!(
                    "cookies.txt: skipping malformed line ({count} tab-separated fields, need 7)"
                );
            }
            continue;
        };
        let domain = domain.trim().trim_matches('.').to_ascii_lowercase();
        let expires_at = expiry(expires.trim(), now);
        if name.is_empty() || domain.is_empty() || expires_at.is_some_and(|at| at <= now) {
            continue;
        }
        cookies.push(StoredCookie {
            name: name.to_string(),
            value: value.to_string(),
            domain,
            host_only: !subdomains.eq_ignore_ascii_case("TRUE"),
            path: if path.starts_with('/') { path } else { "/" }.to_string(),
            secure: secure.eq_ignore_ascii_case("TRUE"),
            expires_at,
        });
    }
    Ok(cookies)
}

// Seconds since 1970, with 0 or nothing for a session cookie
fn expiry(column: &str, now: SystemTime) -> Option<SystemTime> {
    let seconds = column.parse::<i64>().ok().filter(|seconds| *seconds != 0)?;
    let at = UNIX_EPOCH.checked_add(Duration::from_secs(u64::try_from(seconds).unwrap_or(0)))?;
    let latest = now.checked_add(Duration::from_secs(MAX_LIFETIME_SECS))?;
    Some(at.min(latest))
}
