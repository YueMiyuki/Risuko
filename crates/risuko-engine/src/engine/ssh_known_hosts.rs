use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};
use russh::client;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

const FILE_NAME: &str = "sftp_known_hosts.json";

type Pins = HashMap<String, String>;

// Only the places are kept: the file is read on every check, so a pin removed by hand or added
// by another process counts, and writing ours never loses theirs
#[derive(Clone)]
struct Store {
    path: PathBuf,
    // where pins were kept before there was a config folder of our own
    legacy: PathBuf,
}

fn read(path: &Path) -> Result<Option<Pins>, String> {
    let unreadable = |e: &dyn std::fmt::Display| {
        format!(
            "SFTP host-key store at {} could not be read, repair or remove the file: {e}",
            path.display()
        )
    };
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| unreadable(&e)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(unreadable(&e)),
    }
}

fn write(path: &Path, pins: &Pins) -> Result<(), String> {
    let json =
        serde_json::to_string_pretty(pins).map_err(|e| format!("serialize known_hosts: {e}"))?;
    // a partial write must never truncate the pinned hosts
    crate::traits::write_file_atomically(path, json.as_bytes())
}

impl Store {
    fn pins(&self) -> Result<Pins, String> {
        match read(&self.path)? {
            Some(pins) => Ok(pins),
            None => Ok(read(&self.legacy)?.unwrap_or_default()),
        }
    }

    fn migrate(&self) {
        if self.path.exists() {
            return;
        }
        if let Ok(Some(pins)) = read(&self.legacy) {
            if let Err(e) = write(&self.path, &pins) {
                tracing::warn!("SFTP known_hosts migration failed: {e}");
            }
        }
    }

    fn verify_or_pin(&self, host: &str, fingerprint: &str) -> Result<(), String> {
        let mut pins = self.pins()?;
        match pins.get(host) {
            Some(pinned) if pinned == fingerprint => Ok(()),
            Some(pinned) => Err(format!(
                "SFTP host key mismatch for {host}: stored {pinned} got {fingerprint}"
            )),
            None => {
                pins.insert(host.to_string(), fingerprint.to_string());
                write(&self.path, &pins).map_err(|e| {
                    format!("refusing to trust {host} because known_hosts could not be saved: {e}")
                })?;
                tracing::info!("SFTP TOFU: pinning {host} -> {fingerprint}");
                Ok(())
            }
        }
    }
}

struct KnownHosts(Mutex<Store>);

impl KnownHosts {
    fn new(path: PathBuf, legacy: PathBuf) -> Self {
        Self(Mutex::new(Store { path, legacy }))
    }

    async fn use_dir(&self, config_dir: &Path) {
        let mut store = self.0.lock().await;
        store.path = config_dir.join(FILE_NAME);
        let moving = store.clone();
        if let Err(e) = tokio::task::spawn_blocking(move || moving.migrate()).await {
            tracing::warn!("SFTP known_hosts migration failed: {e}");
        }
    }

    // one check at a time, so two first connections cannot both pin
    async fn accepts(&self, host: &str, fingerprint: String) -> bool {
        let store = self.0.lock().await;
        let (checking, host) = (store.clone(), host.to_string());
        let checked =
            tokio::task::spawn_blocking(move || checking.verify_or_pin(&host, &fingerprint))
                .await
                .unwrap_or_else(|e| Err(format!("known_hosts check failed: {e}")));
        checked.map_err(|e| tracing::error!("{e}")).is_ok()
    }
}

fn legacy_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("risuko")
        .join(FILE_NAME)
}

static KNOWN_HOSTS: LazyLock<KnownHosts> =
    LazyLock::new(|| KnownHosts::new(legacy_path(), legacy_path()));

pub async fn init_known_hosts_dir(config_dir: &Path) {
    KNOWN_HOSTS.use_dir(config_dir).await;
}

pub fn fingerprint(key: &russh::keys::PublicKey) -> Result<String, russh::Error> {
    let mut hash = Sha256::new();
    hash.update(key.to_bytes()?);
    Ok(format!(
        "SHA256:{}",
        STANDARD_NO_PAD.encode(hash.finalize())
    ))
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
        let fingerprint = fingerprint(&key.public_key())?;
        Ok(KNOWN_HOSTS.accepts(&self.host_key, fingerprint).await)
    }
}

#[cfg(test)]
mod tests;
