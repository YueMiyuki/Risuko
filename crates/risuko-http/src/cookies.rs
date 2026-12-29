mod netscape;
mod set_cookie;
mod suffix;

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use http::HeaderValue;
use url::Url;

use crate::no_proxy::normalize_host;

const MAX_LIFETIME_SECS: u64 = 400 * 86_400;
const MAX_PER_DOMAIN: usize = 180;

#[derive(Debug)]
struct StoredCookie {
    name: String,
    value: String,
    domain: String,
    host_only: bool,
    path: String,
    secure: bool,
    expires_at: Option<SystemTime>,
}

impl StoredCookie {
    fn is_same(&self, other: &Self) -> bool {
        self.name == other.name && self.domain == other.domain && self.path == other.path
    }

    fn is_expired(&self, now: SystemTime) -> bool {
        self.expires_at.is_some_and(|at| at <= now)
    }
}

#[derive(Default)]
pub struct Jar {
    inner: Mutex<Vec<StoredCookie>>,
}

impl Jar {
    pub fn new() -> Self {
        Self::default()
    }

    fn store(&self) -> MutexGuard<'_, Vec<StoredCookie>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // Reads a cookies.txt file and returns how many cookies it held
    pub fn load_netscape(&self, reader: impl std::io::Read) -> std::io::Result<usize> {
        let parsed = netscape::parse(reader, SystemTime::now())?;
        let count = parsed.len();
        let mut store = self.store();
        for cookie in parsed {
            upsert(&mut store, cookie);
        }
        Ok(count)
    }

    pub fn set_cookies(&self, cookies: &mut dyn Iterator<Item = &HeaderValue>, url: &Url) {
        let Some(host) = url.host_str().map(normalize_host) else {
            return;
        };
        let now = SystemTime::now();
        let mut store = self.store();
        store.retain(|cookie| !cookie.is_expired(now));
        for header in cookies {
            let Some(cookie) = header
                .to_str()
                .ok()
                .and_then(|raw| set_cookie::parse(raw, url.path(), &host, now))
            else {
                continue;
            };
            if cookie.is_expired(now) {
                store.retain(|old| !old.is_same(&cookie));
                continue;
            }
            // A server cannot grow the jar without end
            let is_new = !store.iter().any(|old| old.is_same(&cookie));
            let in_domain = |old: &StoredCookie| old.domain == cookie.domain;
            if is_new && store.iter().filter(|old| in_domain(old)).count() >= MAX_PER_DOMAIN {
                if let Some(oldest) = store.iter().position(in_domain) {
                    store.remove(oldest);
                }
            }
            upsert(&mut store, cookie);
        }
    }

    pub fn cookies(&self, url: &Url) -> Option<HeaderValue> {
        let host = normalize_host(url.host_str()?);
        let is_secure = matches!(url.scheme(), "https" | "wss");
        let now = SystemTime::now();
        let store = self.store();
        let mut matched: Vec<&StoredCookie> = store
            .iter()
            .filter(|cookie| {
                !cookie.is_expired(now)
                    && (!cookie.secure || is_secure)
                    && domain_matches(&host, &cookie.domain, cookie.host_only)
                    && path_matches(url.path(), &cookie.path)
            })
            .collect();
        if matched.is_empty() {
            return None;
        }
        matched.sort_by_key(|cookie| std::cmp::Reverse(cookie.path.len()));
        let header = matched
            .iter()
            .map(|cookie| format!("{}={}", cookie.name, cookie.value))
            .collect::<Vec<_>>()
            .join("; ");
        // `from_str` refuses any non-ASCII value, which would drop every cookie with it
        HeaderValue::from_bytes(header.as_bytes()).ok()
    }
}

fn upsert(store: &mut Vec<StoredCookie>, cookie: StoredCookie) {
    match store.iter_mut().find(|old| old.is_same(&cookie)) {
        Some(old) => *old = cookie,
        None => store.push(cookie),
    }
}

fn domain_matches(host: &str, domain: &str, host_only: bool) -> bool {
    host == domain
        || (!host_only
            && host.parse::<std::net::IpAddr>().is_err()
            && host
                .strip_suffix(domain)
                .is_some_and(|head| head.ends_with('.')))
}

fn path_matches(request: &str, cookie: &str) -> bool {
    let request = if request.is_empty() { "/" } else { request };
    request
        .strip_prefix(cookie)
        .is_some_and(|rest| rest.is_empty() || cookie.ends_with('/') || rest.starts_with('/'))
}

#[cfg(test)]
mod tests;
