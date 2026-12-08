use risuko_util::sync::{Mutex, MutexGuard, RwLock};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::engine::util::now_secs;

const STORE_FILE: &str = "browser_cookies.json";
const MAX_ENTRIES: usize = 200;
const TOUCH_MIN_INTERVAL_SECS: u64 = 3600;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct StoredCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub expires: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CookieEntry {
    pub host: String,
    pub browser_id: String,
    pub user_agent: String,
    pub cookies: Vec<StoredCookie>,
    pub imported_at: u64,
    pub last_validated_at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoreFile {
    entries: HashMap<String, CookieEntry>,
}

#[derive(Default)]
struct PersistState {
    dirty: bool,
    pending_removals: HashSet<String>,
}

pub struct CookieStore {
    path: PathBuf,
    state: RwLock<StoreFile>,
    persist_lock: Mutex<PersistState>,
}

impl CookieStore {
    pub fn new(config_dir: &Path) -> Self {
        let path = config_dir.join(STORE_FILE);
        let state = match load_from_disk(&path) {
            Ok(s) => s,
            Err(err) => {
                tracing::warn!(
                    "cookie store load failed for {}: {err}. Backing up to .corrupt and starting empty",
                    path.display()
                );
                if path.exists() {
                    let backup = path.with_extension(format!("json.corrupt-{}", now_secs()));
                    if let Err(rename_err) = std::fs::rename(&path, &backup) {
                        tracing::error!(
                            "cookie store backup failed (rename {} -> {}): {rename_err}; refusing to overwrite",
                            path.display(),
                            backup.display()
                        );
                        return Self {
                            path: backup,
                            state: RwLock::new(StoreFile::default()),
                            persist_lock: Mutex::new(PersistState::default()),
                        };
                    }
                    tracing::info!("cookie store backup created at {}", backup.display());
                }
                StoreFile::default()
            }
        };
        Self {
            path,
            state: RwLock::new(state),
            persist_lock: Mutex::new(PersistState::default()),
        }
    }

    pub fn find_for_url(&self, target_url: &str) -> Option<CookieEntry> {
        let host = host_of(target_url)?;
        let req_path = path_of(target_url);
        let s = self.state.read();
        let mut candidates: Vec<&CookieEntry> = s
            .entries
            .values()
            .filter(|entry| host_matches(&host, &entry.host))
            .collect();
        if candidates.is_empty() {
            return None;
        }
        candidates.sort_by(|a, b| {
            b.host
                .len()
                .cmp(&a.host.len())
                .then_with(|| a.host.cmp(&b.host))
        });
        for entry in candidates {
            let mut scoped = entry.clone();
            scoped
                .cookies
                .retain(|c| cookie_matches_url(c, &host, &req_path));
            if !scoped.cookies.is_empty() {
                return Some(scoped);
            }
        }
        None
    }

    pub fn upsert(&self, mut entry: CookieEntry) -> Result<(), String> {
        let mut persist = self.persist_lock.lock();
        let now = now_secs();
        if entry.imported_at == 0 {
            entry.imported_at = now;
        }
        entry.last_validated_at = now;

        let key = entry.host.to_ascii_lowercase();
        entry.host = key.clone();
        let mut next = self.state.read().clone();
        next.entries.insert(key, entry);

        if next.entries.len() > MAX_ENTRIES {
            let mut by_age: Vec<(String, u64)> = next
                .entries
                .iter()
                .map(|(k, v)| (k.clone(), v.last_validated_at))
                .collect();
            by_age.sort_by_key(|(_, t)| *t);
            let to_drop = next.entries.len() - MAX_ENTRIES;
            for (host, _) in by_age.into_iter().take(to_drop) {
                next.entries.remove(&host);
            }
        }
        let json = serialize_store(&next)?;
        self.write_serialized(&mut persist, &json)?;
        *self.state.write() = next;
        Ok(())
    }

    pub fn touch(&self, host: &str) {
        let host = host.to_ascii_lowercase();
        {
            let s = self.state.read();
            let Some(entry) = s.entries.get(&host) else {
                return;
            };
            if now_secs().saturating_sub(entry.last_validated_at) < TOUCH_MIN_INTERVAL_SECS {
                return;
            }
        }
        let mut persist = self.persist_lock.lock();
        let now = now_secs();
        let mut next = {
            let s = self.state.read();
            let Some(entry) = s.entries.get(&host) else {
                return;
            };
            if now.saturating_sub(entry.last_validated_at) < TOUCH_MIN_INTERVAL_SECS {
                return;
            }
            s.clone()
        };
        if let Some(entry) = next.entries.get_mut(&host) {
            entry.last_validated_at = now;
        }
        let Ok(json) = serialize_store(&next) else {
            return;
        };
        if self.write_serialized(&mut persist, &json).is_ok() {
            *self.state.write() = next;
        }
    }

    pub fn remove(&self, host: &str) -> Result<bool, String> {
        let host = host.to_ascii_lowercase();
        let mut persist = self.persist_lock.lock();
        // Revoke in memory before persisting so a disk write failure cannot keep serving deleted credentials
        let (removed, was_pending, snapshot) = {
            let mut s = self.state.write();
            let removed = s.entries.remove(&host).is_some();
            let was_pending = persist.pending_removals.contains(&host);
            if !removed && !persist.dirty {
                return Ok(false);
            }
            if removed {
                persist.dirty = true;
                persist.pending_removals.insert(host);
            }
            (removed, was_pending, s.clone())
        };
        let json = serialize_store(&snapshot)?;
        self.write_serialized(&mut persist, &json)?;
        Ok(removed || was_pending)
    }

    pub fn list(&self) -> Vec<CookieEntry> {
        let s = self.state.read();
        let mut entries: Vec<_> = s.entries.values().cloned().collect();
        entries.sort_by_key(|b| std::cmp::Reverse(b.last_validated_at));
        entries
    }

    pub fn clear(&self) -> Result<(), String> {
        let mut persist = self.persist_lock.lock();
        // Revoke all in-memory entries before persisting so a disk write failure cannot keep serving cleared credentials
        {
            let mut s = self.state.write();
            if !s.entries.is_empty() {
                persist.dirty = true;
                persist
                    .pending_removals
                    .extend(s.entries.drain().map(|(host, _)| host));
            }
        }
        let json = serialize_store(&StoreFile::default())?;
        self.write_serialized(&mut persist, &json)?;
        Ok(())
    }

    fn write_serialized(
        &self,
        persist: &mut MutexGuard<'_, PersistState>,
        json: &str,
    ) -> Result<(), String> {
        crate::traits::write_file_atomically(&self.path, json.as_bytes())
            .map_err(|e| format!("write cookie store failed: {e}"))?;
        persist.dirty = false;
        persist.pending_removals.clear();
        Ok(())
    }
}

pub(crate) fn host_of(target_url: &str) -> Option<String> {
    if let Ok(url) = url::Url::parse(target_url) {
        return url.host_str().map(|s| s.to_ascii_lowercase());
    }
    let trimmed = target_url
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    let host = trimmed.split('/').next()?.split(':').next()?;
    if host.is_empty() {
        None
    } else {
        Some(host.to_ascii_lowercase())
    }
}

pub(crate) fn path_of(target_url: &str) -> String {
    if let Ok(url) = url::Url::parse(target_url) {
        let path = url.path();
        return if path.is_empty() {
            "/".to_string()
        } else {
            path.to_string()
        };
    }
    let trimmed = target_url
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    match trimmed.find('/') {
        Some(idx) => trimmed[idx..]
            .split(['?', '#'])
            .next()
            .filter(|p| !p.is_empty())
            .unwrap_or("/")
            .to_string(),
        None => "/".to_string(),
    }
}

fn cookie_domain_matches(request_host: &str, cookie_domain: &str) -> bool {
    let trimmed = cookie_domain.trim();
    if trimmed.is_empty() {
        return true;
    }
    if let Some(domain) = trimmed.strip_prefix('.') {
        !domain.is_empty() && host_matches(request_host, domain)
    } else {
        request_host.eq_ignore_ascii_case(trimmed)
    }
}

fn cookie_path_matches(request_path: &str, cookie_path: &str) -> bool {
    let cp = cookie_path.trim();
    if cp.is_empty() || cp == "/" {
        return true;
    }
    let req = if request_path.is_empty() {
        "/"
    } else {
        request_path
    };
    if req == cp {
        return true;
    }
    if let Some(rest) = req.strip_prefix(cp) {
        cp.ends_with('/') || rest.starts_with('/')
    } else {
        false
    }
}

fn cookie_matches_url(cookie: &StoredCookie, request_host: &str, request_path: &str) -> bool {
    cookie_domain_matches(request_host, &cookie.domain)
        && cookie_path_matches(request_path, &cookie.path)
}

pub(crate) fn host_matches(request_host: &str, entry_host: &str) -> bool {
    if request_host.len() == entry_host.len() {
        return request_host.eq_ignore_ascii_case(entry_host);
    }
    if request_host.len() > entry_host.len() {
        let split = request_host.len() - entry_host.len();
        return request_host.as_bytes()[split - 1] == b'.'
            && request_host[split..].eq_ignore_ascii_case(entry_host);
    }
    false
}

fn load_from_disk(path: &Path) -> Result<StoreFile, String> {
    if !path.exists() {
        return Ok(StoreFile::default());
    }
    let data =
        std::fs::read_to_string(path).map_err(|e| format!("read cookie store failed: {e}"))?;
    serde_json::from_str(&data).map_err(|e| format!("parse cookie store failed: {e}"))
}

fn serialize_store(state: &StoreFile) -> Result<String, String> {
    serde_json::to_string_pretty(state).map_err(|e| format!("serialize cookie store failed: {e}"))
}

pub fn eligible_cookies(cookies: &[StoredCookie]) -> Vec<&StoredCookie> {
    let now = now_secs();
    cookies
        .iter()
        .filter(|c| c.expires.is_none_or(|exp| exp > now))
        .filter(|c| is_safe_cookie_field(&c.name) && is_safe_cookie_field(&c.value))
        .collect()
}

pub fn cookies_to_header_for(cookies: &[StoredCookie], secure_transport: bool) -> String {
    eligible_cookies(cookies)
        .into_iter()
        .filter(|c| secure_transport || !c.secure)
        .map(|c| format!("{}={}", c.name, c.value))
        .collect::<Vec<_>>()
        .join("; ")
}

fn is_safe_cookie_field(s: &str) -> bool {
    !s.chars().any(|c| c.is_control() || c == ';')
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn dummy_entry(host: &str) -> CookieEntry {
        CookieEntry {
            host: host.to_string(),
            browser_id: "chrome".into(),
            user_agent: "ua".into(),
            cookies: vec![StoredCookie {
                name: "cf_clearance".into(),
                value: "abc".into(),
                domain: format!(".{host}"),
                path: "/".into(),
                secure: true,
                http_only: false,
                expires: None,
            }],
            imported_at: 0,
            last_validated_at: 0,
        }
    }

    #[test]
    fn upsert_and_find_exact() {
        let dir = TempDir::new().unwrap();
        let store = CookieStore::new(dir.path());
        store.upsert(dummy_entry("example.com")).unwrap();
        let hit = store.find_for_url("https://example.com/foo").unwrap();
        assert_eq!(hit.host, "example.com");
        assert_eq!(hit.cookies[0].name, "cf_clearance");
    }

    #[test]
    fn find_for_url_subdomain() {
        let dir = TempDir::new().unwrap();
        let store = CookieStore::new(dir.path());
        store.upsert(dummy_entry("example.com")).unwrap();
        let hit = store.find_for_url("https://dl.example.com/file.zip");
        assert!(hit.is_some());
    }

    #[test]
    fn find_for_url_unrelated_host_misses() {
        let dir = TempDir::new().unwrap();
        let store = CookieStore::new(dir.path());
        store.upsert(dummy_entry("example.com")).unwrap();
        assert!(store.find_for_url("https://attacker.com/foo").is_none());
        assert!(store.find_for_url("https://notexample.com/foo").is_none());
    }

    #[test]
    fn persist_and_reload() {
        let dir = TempDir::new().unwrap();
        {
            let store = CookieStore::new(dir.path());
            store.upsert(dummy_entry("example.com")).unwrap();
        }
        let store = CookieStore::new(dir.path());
        assert!(store.find_for_url("https://example.com").is_some());
    }

    #[test]
    fn remove_works() {
        let dir = TempDir::new().unwrap();
        let store = CookieStore::new(dir.path());
        store.upsert(dummy_entry("example.com")).unwrap();
        assert!(store.remove("example.com").unwrap());
        assert!(!store.remove("example.com").unwrap());
        assert!(store.find_for_url("https://example.com").is_none());
    }

    #[test]
    fn lru_eviction() {
        let dir = TempDir::new().unwrap();
        let store = CookieStore::new(dir.path());
        for i in 0..(MAX_ENTRIES + 5) {
            let mut e = dummy_entry(&format!("h{i}.example.com"));
            e.last_validated_at = i as u64;
            e.imported_at = i as u64;
            store.upsert(e).unwrap();
            store.state.write().entries.values_mut().for_each(|e| {
                if e.host == format!("h{i}.example.com") {
                    e.last_validated_at = i as u64;
                }
            });
        }
        let listed = store.list();
        assert!(listed.len() <= MAX_ENTRIES);
        assert!(store.find_for_url("https://h0.example.com").is_none());
    }

    #[test]
    fn cookies_to_header_format() {
        let cs = vec![
            StoredCookie {
                name: "a".into(),
                value: "1".into(),
                ..Default::default()
            },
            StoredCookie {
                name: "b".into(),
                value: "two".into(),
                ..Default::default()
            },
        ];
        assert_eq!(cookies_to_header_for(&cs, true), "a=1; b=two");
    }

    #[test]
    fn cookies_to_header_for_drops_secure_cookies_over_plain_http() {
        let cs = vec![
            StoredCookie {
                name: "s".into(),
                value: "1".into(),
                secure: true,
                ..Default::default()
            },
            StoredCookie {
                name: "p".into(),
                value: "2".into(),
                ..Default::default()
            },
        ];
        assert_eq!(cookies_to_header_for(&cs, true), "s=1; p=2");
        assert_eq!(cookies_to_header_for(&cs, false), "p=2");
    }

    #[test]
    fn cookies_to_header_drops_injection_and_expired() {
        let now = now_secs();
        let cs = vec![
            StoredCookie {
                name: "evil".into(),
                value: "x\r\nX-Injected: 1".into(),
                ..Default::default()
            },
            StoredCookie {
                name: "split".into(),
                value: "a; admin=1".into(),
                ..Default::default()
            },
            StoredCookie {
                name: "stale".into(),
                value: "1".into(),
                expires: Some(now.saturating_sub(10)),
                ..Default::default()
            },
            StoredCookie {
                name: "good".into(),
                value: "ok".into(),
                expires: Some(now + 3600),
                ..Default::default()
            },
        ];
        assert_eq!(cookies_to_header_for(&cs, true), "good=ok");
        assert_eq!(
            eligible_cookies(&cs)
                .into_iter()
                .map(|cookie| cookie.name.as_str())
                .collect::<Vec<_>>(),
            vec!["good"]
        );
    }

    #[test]
    fn corrupted_store_is_backed_up_not_overwritten() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(STORE_FILE);
        std::fs::write(&path, b"{not valid json").unwrap();

        let store = CookieStore::new(dir.path());
        assert!(store.list().is_empty());
        assert!(
            !path.exists(),
            "original corrupt file should be moved aside"
        );

        let backups: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("browser_cookies.json.corrupt-")
            })
            .collect();
        assert_eq!(backups.len(), 1, "expected exactly one .corrupt-* backup");

        store.upsert(dummy_entry("example.com")).unwrap();
        assert!(path.exists());
        assert!(backups[0].path().exists());
    }

    #[test]
    fn touch_only_restamps_stale_entries() {
        let dir = TempDir::new().unwrap();
        let store = CookieStore::new(dir.path());
        store.upsert(dummy_entry("example.com")).unwrap();
        let stamp =
            |store: &CookieStore| store.state.read().entries["example.com"].last_validated_at;
        let fresh = stamp(&store);
        store
            .state
            .write()
            .entries
            .get_mut("example.com")
            .unwrap()
            .last_validated_at = fresh - 10;
        store.touch("example.com");
        assert_eq!(
            stamp(&store),
            fresh - 10,
            "fresh stamp must not be rewritten"
        );

        store
            .state
            .write()
            .entries
            .get_mut("example.com")
            .unwrap()
            .last_validated_at = fresh - 2 * TOUCH_MIN_INTERVAL_SECS;
        store.touch("example.com");
        assert!(stamp(&store) >= fresh);
    }

    #[test]
    fn persist_lock_serializes_mutations_without_blocking_readers() {
        let dir = TempDir::new().unwrap();
        let store = std::sync::Arc::new(CookieStore::new(dir.path()));
        store.upsert(dummy_entry("example.com")).unwrap();

        let guard = store.persist_lock.lock();
        assert!(store.find_for_url("https://example.com").is_some());
        assert_eq!(store.list().len(), 1);

        let (tx, rx) = std::sync::mpsc::channel();
        let store_bg = std::sync::Arc::clone(&store);
        let handle = std::thread::spawn(move || {
            tx.send(()).unwrap();
            store_bg.clear().unwrap();
        });
        rx.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(store.find_for_url("https://example.com").is_some());

        drop(guard);
        handle.join().unwrap();

        assert!(store.list().is_empty());
        let reloaded = CookieStore::new(dir.path());
        assert!(reloaded.list().is_empty());
    }

    #[test]
    fn failed_upsert_leaves_in_memory_state_unchanged() {
        let dir = TempDir::new().unwrap();
        let store = CookieStore::new(dir.path());
        store.upsert(dummy_entry("kept.example")).unwrap();

        let blocker = dir.path().join("not-a-dir");
        std::fs::write(&blocker, b"file").unwrap();
        let failing = CookieStore {
            path: blocker.join(STORE_FILE),
            state: RwLock::new(store.state.read().clone()),
            persist_lock: Mutex::new(PersistState::default()),
        };

        assert!(failing.upsert(dummy_entry("uncommitted.example")).is_err());
        assert!(failing
            .find_for_url("https://uncommitted.example/a")
            .is_none());
        assert!(failing.find_for_url("https://kept.example/a").is_some());
    }

    #[test]
    fn failed_remove_revokes_immediately_and_persists_on_retry_after_recovery() {
        let dir = TempDir::new().unwrap();
        let store_dir = dir.path().join("store");
        std::fs::create_dir_all(&store_dir).unwrap();
        let store = CookieStore::new(&store_dir);
        store.upsert(dummy_entry("evicted.example")).unwrap();
        store.upsert(dummy_entry("other.example")).unwrap();

        let saved_dir = dir.path().join("store-saved");
        std::fs::rename(&store_dir, &saved_dir).unwrap();
        std::fs::write(&store_dir, b"blocked").unwrap();

        assert!(store.remove("evicted.example").is_err());
        assert!(store.find_for_url("https://evicted.example/a").is_none());
        let remaining: Vec<String> = store.list().into_iter().map(|e| e.host).collect();
        assert_eq!(remaining, vec!["other.example"]);
        assert!(store.remove("evicted.example").is_err());

        std::fs::remove_file(&store_dir).unwrap();
        std::fs::rename(&saved_dir, &store_dir).unwrap();
        assert!(
            CookieStore::new(&store_dir)
                .find_for_url("https://evicted.example/a")
                .is_some(),
            "stale entry should still be on disk before retry"
        );

        assert_eq!(store.remove("evicted.example"), Ok(true));
        assert_eq!(store.remove("evicted.example"), Ok(false));

        let reloaded = CookieStore::new(&store_dir);
        assert!(reloaded.find_for_url("https://evicted.example/a").is_none());
        assert!(reloaded.find_for_url("https://other.example/a").is_some());
    }

    #[test]
    fn failed_clear_revokes_immediately_and_persists_on_retry_after_recovery() {
        let dir = TempDir::new().unwrap();
        let store_dir = dir.path().join("store");
        std::fs::create_dir_all(&store_dir).unwrap();
        let store = CookieStore::new(&store_dir);
        store.upsert(dummy_entry("first.example")).unwrap();
        store.upsert(dummy_entry("second.example")).unwrap();

        let saved_dir = dir.path().join("store-saved");
        std::fs::rename(&store_dir, &saved_dir).unwrap();
        std::fs::write(&store_dir, b"blocked").unwrap();

        assert!(store.clear().is_err());
        assert!(store.find_for_url("https://first.example/a").is_none());
        assert!(store.find_for_url("https://second.example/a").is_none());
        assert!(store.list().is_empty());
        assert!(store.remove("first.example").is_err());

        std::fs::remove_file(&store_dir).unwrap();
        std::fs::rename(&saved_dir, &store_dir).unwrap();

        assert_eq!(store.remove("first.example"), Ok(true));
        assert_eq!(store.remove("second.example"), Ok(false));

        let reloaded = CookieStore::new(&store_dir);
        assert!(reloaded.find_for_url("https://first.example/a").is_none());
        assert!(reloaded.find_for_url("https://second.example/a").is_none());
        assert!(reloaded.list().is_empty());
    }

    #[test]
    fn find_for_url_enforces_host_only_vs_dot_domain_and_path_scoping() {
        let dir = TempDir::new().unwrap();
        let store = CookieStore::new(dir.path());
        store
            .upsert(CookieEntry {
                host: "example.com".into(),
                cookies: vec![
                    StoredCookie {
                        name: "host_only".into(),
                        value: "1".into(),
                        domain: "example.com".into(),
                        path: "/app".into(),
                        ..Default::default()
                    },
                    StoredCookie {
                        name: "wide".into(),
                        value: "2".into(),
                        domain: ".example.com".into(),
                        path: "/app".into(),
                        ..Default::default()
                    },
                    StoredCookie {
                        name: "empty_path".into(),
                        value: "3".into(),
                        domain: ".example.com".into(),
                        path: String::new(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            })
            .unwrap();

        let names = |url: &str| -> Vec<String> {
            store
                .find_for_url(url)
                .map(|e| e.cookies.into_iter().map(|c| c.name).collect())
                .unwrap_or_default()
        };

        assert_eq!(
            names("https://example.com/app"),
            vec!["host_only", "wide", "empty_path"]
        );
        assert_eq!(
            names("https://example.com/app/file.bin"),
            vec!["host_only", "wide", "empty_path"]
        );
        assert_eq!(names("https://example.com/application"), vec!["empty_path"]);
        assert_eq!(names("https://example.com"), vec!["empty_path"]);
        assert_eq!(
            names("https://sub.example.com/app/file.bin"),
            vec!["wide", "empty_path"]
        );
        assert_eq!(
            names("https://sub.example.com/application"),
            vec!["empty_path"]
        );
    }

    #[test]
    fn find_for_url_falls_back_to_parent_domain_when_exact_host_has_no_matching_cookies() {
        let dir = TempDir::new().unwrap();
        let store = CookieStore::new(dir.path());
        store
            .upsert(CookieEntry {
                host: "sub.example.com".into(),
                cookies: vec![StoredCookie {
                    name: "admin".into(),
                    value: "only".into(),
                    domain: "sub.example.com".into(),
                    path: "/admin".into(),
                    ..Default::default()
                }],
                ..Default::default()
            })
            .unwrap();
        store
            .upsert(CookieEntry {
                host: "example.com".into(),
                cookies: vec![StoredCookie {
                    name: "parent".into(),
                    value: "ok".into(),
                    domain: ".example.com".into(),
                    path: "/".into(),
                    ..Default::default()
                }],
                ..Default::default()
            })
            .unwrap();

        let hit = store
            .find_for_url("https://sub.example.com/downloads/file.bin")
            .expect("should fall back to parent entry");
        assert_eq!(hit.host, "example.com");
        assert_eq!(hit.cookies.len(), 1);
        assert_eq!(hit.cookies[0].name, "parent");

        let exact = store
            .find_for_url("https://sub.example.com/admin/panel")
            .expect("exact host matches /admin");
        assert_eq!(exact.host, "sub.example.com");
        assert_eq!(exact.cookies[0].name, "admin");
    }
}
