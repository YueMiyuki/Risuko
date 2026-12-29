use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::hash::{hash_file, hashset_matches};
use crate::partial::{decode_hashset, remove_quiet, write_atomic};
use crate::protocol::{is_user_hash, new_user_hash};

const USER_HASH_FILENAME: &str = "ed2k-userhash";
const KNOWN_DIR: &str = "ed2k-known";
const KNOWN_VERSION: u32 = 1;

// each file is hashed on several threads, so only a few files at once
pub(super) static HASH_SLOTS: Semaphore = Semaphore::const_new(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    pub len: u64,
    pub mtime_secs: u64,
    pub mtime_nanos: u32,
}

impl FileStamp {
    pub fn of(path: &Path) -> io::Result<Self> {
        Self::from_metadata(&std::fs::metadata(path)?)
    }

    pub(super) fn from_metadata(meta: &std::fs::Metadata) -> io::Result<Self> {
        let modified = meta
            .modified()?
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Ok(Self {
            len: meta.len(),
            mtime_secs: modified.as_secs(),
            mtime_nanos: modified.subsec_nanos(),
        })
    }
}

#[derive(Serialize, Deserialize)]
struct KnownRecord {
    version: u32,
    file_hash: String,
    path: String,
    stamp: FileStamp,
    hashset: Vec<String>,
}

fn known_path(config_dir: &Path, hash: &[u8; 16]) -> PathBuf {
    config_dir
        .join(KNOWN_DIR)
        .join(format!("{}.json", hex::encode(hash)))
}

fn write_in_new_dir(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_atomic(path, data)
}

fn save_known(
    config_dir: &Path,
    file_hash: &[u8; 16],
    path: &Path,
    stamp: FileStamp,
    hashset: &[[u8; 16]],
) -> io::Result<()> {
    let path = path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "path is not UTF-8"))?;
    let record = KnownRecord {
        version: KNOWN_VERSION,
        file_hash: hex::encode(file_hash),
        path: path.to_string(),
        stamp,
        hashset: hashset.iter().map(hex::encode).collect(),
    };
    let data = serde_json::to_vec(&record).map_err(io::Error::other)?;
    write_in_new_dir(&known_path(config_dir, file_hash), &data)
}

pub(super) fn known_hashset(
    config_dir: &Path,
    file_hash: &[u8; 16],
    path: &Path,
    stamp: FileStamp,
) -> Option<Vec<[u8; 16]>> {
    let bytes = std::fs::read(known_path(config_dir, file_hash)).ok()?;
    let record: KnownRecord = serde_json::from_slice(&bytes).ok()?;
    if record.version != KNOWN_VERSION
        || !record
            .file_hash
            .eq_ignore_ascii_case(&hex::encode(file_hash))
        || Some(record.path.as_str()) != path.to_str()
        || record.stamp != stamp
    {
        return None;
    }
    let hashset = decode_hashset(&record.hashset)?;
    hashset_matches(file_hash, stamp.len, &hashset).then_some(hashset)
}

pub fn remove_known(config_dir: &Path, file_hash: &[u8; 16]) {
    remove_quiet(&known_path(config_dir, file_hash));
}

#[derive(Debug, Clone)]
pub struct VerifiedFile {
    pub hashset: Vec<[u8; 16]>,
    pub stamp: FileStamp,
}

fn stamp_of(path: &Path) -> Result<FileStamp, String> {
    FileStamp::of(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))
}

fn remember(
    config_dir: &Path,
    path: &Path,
    file_hash: &[u8; 16],
    stamp: FileStamp,
    hashset: Vec<[u8; 16]>,
) -> VerifiedFile {
    if let Err(e) = save_known(config_dir, file_hash, path, stamp, &hashset) {
        tracing::warn!("[ed2k] could not save known-file record: {e}");
    }
    VerifiedFile { hashset, stamp }
}

pub async fn remember_complete_file(
    config_dir: PathBuf,
    path: PathBuf,
    file_hash: [u8; 16],
    hashset: Vec<[u8; 16]>,
) -> Result<VerifiedFile, String> {
    tokio::task::spawn_blocking(move || {
        let stamp = stamp_of(&path)?;
        if !hashset_matches(&file_hash, stamp.len, &hashset) {
            return Err("Part hashes do not match the file hash".to_string());
        }
        Ok(remember(&config_dir, &path, &file_hash, stamp, hashset))
    })
    .await
    .map_err(|e| format!("Known-file task failed: {e}"))?
}

enum KnownCheck {
    Hit(VerifiedFile),
    Miss(FileStamp),
}

fn check_known_file(
    config_dir: &Path,
    path: &Path,
    file_hash: &[u8; 16],
    file_size: u64,
) -> Result<KnownCheck, String> {
    let stamp = stamp_of(path)?;
    if stamp.len != file_size {
        return Err(format!(
            "{} is {} bytes, expected {}",
            path.display(),
            stamp.len,
            file_size
        ));
    }
    Ok(match known_hashset(config_dir, file_hash, path, stamp) {
        Some(hashset) => KnownCheck::Hit(VerifiedFile { hashset, stamp }),
        None => KnownCheck::Miss(stamp),
    })
}

async fn unless_cancelled<T>(
    cancel: &CancellationToken,
    work: impl std::future::Future<Output = T>,
) -> Result<T, String> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err("cancelled".to_string()),
        done = work => Ok(done),
    }
}

async fn blocking<T: Send + 'static>(
    cancel: &CancellationToken,
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    if cancel.is_cancelled() {
        return Err("cancelled".to_string());
    }
    unless_cancelled(cancel, tokio::task::spawn_blocking(work))
        .await?
        .map_err(|e| format!("Hash task failed: {e}"))?
}

// hashes the file unless its record shows that it did not change since the last time
pub async fn verify_complete_file(
    config_dir: PathBuf,
    path: PathBuf,
    file_hash: [u8; 16],
    file_size: u64,
    cancel: CancellationToken,
) -> Result<VerifiedFile, String> {
    let check = {
        let (config_dir, path) = (config_dir.clone(), path.clone());
        move || check_known_file(&config_dir, &path, &file_hash, file_size)
    };
    if let KnownCheck::Hit(verified) = blocking(&cancel, check.clone()).await? {
        return Ok(verified);
    }
    let slot = unless_cancelled(&cancel, HASH_SLOTS.acquire())
        .await?
        .map_err(|e| format!("Hash semaphore closed: {e}"))?;
    let token = cancel.clone();
    blocking(&cancel, move || {
        let _slot = slot;
        let stamp = match check()? {
            KnownCheck::Hit(verified) => return Ok(verified),
            KnownCheck::Miss(stamp) => stamp,
        };
        let (hash, hashset) = hash_file(&path, &token).map_err(|e| match e.kind() {
            io::ErrorKind::Interrupted => "cancelled".to_string(),
            _ => format!("Cannot hash {}: {e}", path.display()),
        })?;
        if hash != file_hash {
            return Err(format!(
                "{} no longer matches its eD2K hash",
                path.display()
            ));
        }
        if stamp_of(&path)? != stamp {
            return Err(format!("{} changed while it was hashed", path.display()));
        }
        Ok(remember(&config_dir, &path, &file_hash, stamp, hashset))
    })
    .await
}

pub fn load_or_create_user_hash(config_dir: &Path) -> io::Result<[u8; 16]> {
    let path = config_dir.join(USER_HASH_FILENAME);
    let stored = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| hex::decode(text.trim()).ok())
        .and_then(|bytes| <[u8; 16]>::try_from(bytes).ok())
        .filter(is_user_hash);
    if let Some(hash) = stored {
        return Ok(hash);
    }
    let hash = new_user_hash();
    write_in_new_dir(&path, hex::encode(hash).as_bytes())?;
    Ok(hash)
}
