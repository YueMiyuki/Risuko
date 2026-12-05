use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::LazyLock;

use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};
use russh::client;
use sha2::{Digest, Sha256};

struct KnownHosts {
    path: PathBuf,
    map: HashMap<String, String>,
    readable: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum KeyDecision {
    Accept,
    Mismatch,
    Pin,
    StoreUnreadable,
}

fn decide(store: &KnownHosts, host_key: &str, fingerprint: &str) -> KeyDecision {
    if !store.readable {
        return KeyDecision::StoreUnreadable;
    }
    match store.map.get(host_key) {
        Some(existing) if existing == fingerprint => KeyDecision::Accept,
        Some(_) => KeyDecision::Mismatch,
        None => KeyDecision::Pin,
    }
}

fn legacy_known_hosts_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("risuko")
        .join("sftp_known_hosts.json")
}

impl KnownHosts {
    fn load() -> Self {
        Self::load_from(legacy_known_hosts_path())
    }

    fn load_or_migrate(path: PathBuf, legacy_path: Option<PathBuf>) -> Self {
        if path.exists() {
            return Self::load_from(path);
        }
        if let Some(legacy) = legacy_path.filter(|legacy| *legacy != path && legacy.exists()) {
            let legacy_store = Self::load_from(legacy.clone());
            if !legacy_store.readable {
                return Self {
                    path,
                    map: HashMap::new(),
                    readable: false,
                };
            }
            if !legacy_store.map.is_empty() {
                if let Err(e) = Self::write_to_disk(&path, &legacy_store.map) {
                    tracing::warn!(
                        "SFTP known_hosts migration from {} to {} failed: {e}",
                        legacy.display(),
                        path.display()
                    );
                } else {
                    tracing::info!(
                        "Migrated {} SFTP host key pin(s) from {} to {}",
                        legacy_store.map.len(),
                        legacy.display(),
                        path.display()
                    );
                }
            }
            return Self {
                path,
                map: legacy_store.map,
                readable: true,
            };
        }
        Self::load_from(path)
    }

    fn load_from(path: PathBuf) -> Self {
        let result = match std::fs::read_to_string(&path) {
            Ok(s) => serde_json::from_str::<HashMap<String, String>>(&s).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
            Err(e) => Err(e.to_string()),
        };
        match result {
            Ok(map) => Self {
                path,
                map,
                readable: true,
            },
            Err(e) => {
                tracing::error!(
                    "SFTP known_hosts at {} is unreadable: {}",
                    path.display(),
                    e
                );
                Self {
                    path,
                    map: HashMap::new(),
                    readable: false,
                }
            }
        }
    }

    fn write_to_disk(path: &std::path::Path, map: &HashMap<String, String>) -> Result<(), String> {
        let s =
            serde_json::to_string_pretty(map).map_err(|e| format!("serialize known_hosts: {e}"))?;
        // A partial write must never truncate existing pinned hosts
        crate::traits::write_file_atomically(path, s.as_bytes())
    }
}

struct KnownHostsStore {
    inner: tokio::sync::Mutex<KnownHosts>,
}

impl KnownHostsStore {
    fn new(hosts: KnownHosts) -> Self {
        Self {
            inner: tokio::sync::Mutex::new(hosts),
        }
    }

    async fn init_dir(&self, config_dir: &std::path::Path, legacy_path: Option<PathBuf>) {
        let path = config_dir.join("sftp_known_hosts.json");
        let mut store = self.inner.lock().await;
        if store.path == path {
            return;
        }
        let target = path.clone();
        let loaded =
            tokio::task::spawn_blocking(move || KnownHosts::load_or_migrate(target, legacy_path))
                .await
                .unwrap_or_else(|e| {
                    tracing::error!(
                        "SFTP known_hosts load task failed for {}: {e}",
                        path.display()
                    );
                    KnownHosts {
                        path,
                        map: HashMap::new(),
                        readable: false,
                    }
                });
        *store = loaded;
    }

    async fn verify_or_pin(&self, host_key: &str, fp: String) -> bool {
        let mut store = self.inner.lock().await;
        match decide(&store, host_key, &fp) {
            KeyDecision::Accept => true,
            KeyDecision::Mismatch => {
                tracing::warn!(
                    "SFTP host key mismatch for {}: stored {} got {}",
                    host_key,
                    store
                        .map
                        .get(host_key)
                        .map(String::as_str)
                        .unwrap_or_default(),
                    fp
                );
                false
            }
            KeyDecision::StoreUnreadable => {
                tracing::error!(
                    "SFTP host-key store at {} could not be read, refusing connection to {}; repair or remove the file",
                    store.path.display(),
                    host_key
                );
                false
            }
            KeyDecision::Pin => {
                let path = store.path.clone();
                let mut next = store.map.clone();
                next.insert(host_key.to_string(), fp.clone());
                let write_result =
                    tokio::task::spawn_blocking(move || KnownHosts::write_to_disk(&path, &next))
                        .await
                        .map_err(|e| format!("known_hosts task failed: {e}"))
                        .and_then(|res| res);
                if let Err(e) = write_result {
                    tracing::error!(
                        "SFTP TOFU: refusing to trust {} because known_hosts persist failed: {}",
                        host_key,
                        e
                    );
                    return false;
                }
                tracing::info!("SFTP TOFU: pinning {} -> {}", host_key, fp);
                store.map.insert(host_key.to_string(), fp);
                true
            }
        }
    }
}

static KNOWN_HOSTS: LazyLock<KnownHostsStore> =
    LazyLock::new(|| KnownHostsStore::new(KnownHosts::load()));

pub async fn init_known_hosts_dir(config_dir: &std::path::Path) {
    KNOWN_HOSTS
        .init_dir(config_dir, Some(legacy_known_hosts_path()))
        .await;
}

pub fn fingerprint(key: &russh::keys::PublicKey) -> Result<String, russh::Error> {
    let mut h = Sha256::new();
    h.update(key.to_bytes()?);
    Ok(format!("SHA256:{}", STANDARD_NO_PAD.encode(h.finalize())))
}

pub struct TofuHandler {
    pub host_key: String,
}

impl TofuHandler {
    pub fn new(host_key: String) -> Self {
        Self { host_key }
    }
}

impl client::Handler for TofuHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fp = match fingerprint(&key.public_key()) {
            Ok(fp) => fp,
            Err(e) => {
                tracing::warn!(
                    "SFTP host key fingerprint failed for {}: {} — refusing connection",
                    self.host_key,
                    e
                );
                return Ok(false);
            }
        };
        Ok(KNOWN_HOSTS.verify_or_pin(&self.host_key, fp).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(readable: bool, entries: &[(&str, &str)]) -> KnownHosts {
        KnownHosts {
            path: PathBuf::from("sftp_known_hosts.json"),
            map: entries
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            readable,
        }
    }

    #[test]
    fn missing_file_means_no_pins_yet() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = KnownHosts::load_from(dir.path().join("sftp_known_hosts.json"));
        assert!(loaded.map.is_empty());
        assert!(loaded.readable);
    }

    #[test]
    fn valid_file_is_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sftp_known_hosts.json");
        std::fs::write(&path, r#"{"host:22":"SHA256:abc"}"#).unwrap();
        let loaded = KnownHosts::load_from(path);
        assert_eq!(loaded.map.len(), 1);
        assert_eq!(
            loaded.map.get("host:22").map(String::as_str),
            Some("SHA256:abc")
        );
        assert!(loaded.readable);
    }

    #[test]
    fn damaged_file_is_not_treated_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sftp_known_hosts.json");
        std::fs::write(&path, r#"{"host:22":"#).unwrap();
        let loaded = KnownHosts::load_from(path);
        assert!(!loaded.readable);
    }

    #[test]
    fn unreadable_store_refuses_every_host() {
        let unreadable = store(false, &[]);
        assert_eq!(
            decide(&unreadable, "new:22", "SHA256:abc"),
            KeyDecision::StoreUnreadable
        );
        let unreadable = store(false, &[("known:22", "SHA256:abc")]);
        assert_eq!(
            decide(&unreadable, "known:22", "SHA256:abc"),
            KeyDecision::StoreUnreadable
        );
        assert_eq!(
            decide(&unreadable, "other:22", "SHA256:abc"),
            KeyDecision::StoreUnreadable
        );
    }

    #[test]
    fn unknown_host_in_readable_store_is_pinned() {
        let readable = store(true, &[("known:22", "SHA256:abc")]);
        assert_eq!(decide(&readable, "new:22", "SHA256:def"), KeyDecision::Pin);
    }

    #[test]
    fn matching_pin_is_accepted() {
        let readable = store(true, &[("known:22", "SHA256:abc")]);
        assert_eq!(
            decide(&readable, "known:22", "SHA256:abc"),
            KeyDecision::Accept
        );
    }

    #[test]
    fn different_pin_is_a_mismatch() {
        let readable = store(true, &[("known:22", "SHA256:abc")]);
        assert_eq!(
            decide(&readable, "known:22", "SHA256:def"),
            KeyDecision::Mismatch
        );
    }

    #[tokio::test]
    async fn concurrent_first_time_pins_never_lose_entries_or_persist_mitm() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sftp_known_hosts.json");
        let store = std::sync::Arc::new(KnownHostsStore::new(KnownHosts::load_from(path.clone())));

        let mut joins = Vec::new();
        for i in 0..8 {
            let store = std::sync::Arc::clone(&store);
            joins.push(tokio::spawn(async move {
                let host = format!("host-{i}.example:22");
                let fp = format!("SHA256:fp-{i}");
                assert!(store.verify_or_pin(&host, fp).await);
            }));
        }
        for j in joins {
            j.await.unwrap();
        }

        let reloaded = KnownHosts::load_from(path.clone());
        assert_eq!(reloaded.map.len(), 8);
        for i in 0..8 {
            assert_eq!(
                reloaded
                    .map
                    .get(&format!("host-{i}.example:22"))
                    .map(String::as_str),
                Some(format!("SHA256:fp-{i}").as_str())
            );
        }

        let s1 = std::sync::Arc::clone(&store);
        let s2 = std::sync::Arc::clone(&store);
        let (r1, r2) = tokio::join!(
            s1.verify_or_pin("race.example:22", "SHA256:real".into()),
            s2.verify_or_pin("race.example:22", "SHA256:mitm".into()),
        );
        assert_ne!(r1, r2, "exactly one concurrent fingerprint must win");
        let expected_winner = if r1 { "SHA256:real" } else { "SHA256:mitm" };
        let after = KnownHosts::load_from(path);
        assert_eq!(
            after.map.get("race.example:22").map(String::as_str),
            Some(expected_winner)
        );
    }

    #[tokio::test]
    async fn init_dir_migrates_legacy_pins_when_target_is_missing() {
        let legacy_dir = tempfile::tempdir().unwrap();
        let legacy_path = legacy_dir.path().join("sftp_known_hosts.json");
        std::fs::write(&legacy_path, r#"{"legacy.example:22":"SHA256:oldpin"}"#).unwrap();

        let new_dir = tempfile::tempdir().unwrap();
        let store = KnownHostsStore::new(KnownHosts {
            path: PathBuf::new(),
            map: HashMap::new(),
            readable: true,
        });
        store
            .init_dir(new_dir.path(), Some(legacy_path.clone()))
            .await;

        assert!(
            store
                .verify_or_pin("legacy.example:22", "SHA256:oldpin".into())
                .await
        );
        assert!(
            !store
                .verify_or_pin("legacy.example:22", "SHA256:other".into())
                .await
        );
        let migrated_path = new_dir.path().join("sftp_known_hosts.json");
        assert!(migrated_path.exists());
        assert_eq!(
            KnownHosts::load_from(migrated_path)
                .map
                .get("legacy.example:22")
                .map(String::as_str),
            Some("SHA256:oldpin")
        );

        let existing_dir = tempfile::tempdir().unwrap();
        let existing_path = existing_dir.path().join("sftp_known_hosts.json");
        std::fs::write(&existing_path, r#"{"new.example:22":"SHA256:newpin"}"#).unwrap();
        store.init_dir(existing_dir.path(), Some(legacy_path)).await;
        assert!(
            store
                .verify_or_pin("new.example:22", "SHA256:newpin".into())
                .await
        );
        assert_eq!(store.inner.lock().await.map.get("legacy.example:22"), None);
    }
}
