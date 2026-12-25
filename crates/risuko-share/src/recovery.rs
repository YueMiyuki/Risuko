use crate::{
    staging::{deepest_existing_dir, STAGING_OWNER_FILE, STAGING_PREFIX},
    volume::{
        decode_recovery_volume_id, encode_recovery_volume_id, recovery_volume_id, RecoveryVolumeId,
    },
};
#[cfg(unix)]
use std::ffi::OsStr;
#[cfg(windows)]
use std::ffi::OsString;
use std::{
    collections::HashSet,
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

pub(crate) const STAGING_RECORD_PREFIX: &str = "stage-";

pub(crate) const STAGING_RECORD_SUFFIX: &str = ".meta";

const STAGING_RECORD_MAGIC_V1: &[u8; 6] = b"RSHS1\0";

const STAGING_RECORD_MAGIC_V2: &[u8; 6] = b"RSHS2\0";

pub(crate) static ACTIVE_STAGING_RECORDS: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn encode_path_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect()
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        path.to_string_lossy().as_bytes().to_vec()
    }
}

fn decode_path_bytes(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(OsStr::from_bytes(bytes)))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        if bytes.len() % 2 != 0 {
            return None;
        }
        let wide: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&chunk| u16::from_le_bytes(chunk))
            .collect();
        Some(PathBuf::from(OsString::from_wide(&wide)))
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        std::str::from_utf8(bytes).ok().map(PathBuf::from)
    }
}

fn encode_staging_record(
    token: &str,
    staged_path: &Path,
    volume: Option<&RecoveryVolumeId>,
) -> io::Result<Vec<u8>> {
    let token_bytes = token.as_bytes();
    let path_bytes = encode_path_bytes(staged_path);
    let vol_bytes = encode_recovery_volume_id(volume);
    let token_len = u32::try_from(token_bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "staging token too long"))?;
    let path_len = u32::try_from(path_bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "staging path too long"))?;
    let vol_len = u32::try_from(vol_bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "staging volume too long"))?;
    let mut out = Vec::with_capacity(
        STAGING_RECORD_MAGIC_V2.len() + 12 + token_bytes.len() + path_bytes.len() + vol_bytes.len(),
    );
    out.extend_from_slice(STAGING_RECORD_MAGIC_V2);
    out.extend_from_slice(&token_len.to_le_bytes());
    out.extend_from_slice(token_bytes);
    out.extend_from_slice(&path_len.to_le_bytes());
    out.extend_from_slice(&path_bytes);
    out.extend_from_slice(&vol_len.to_le_bytes());
    out.extend_from_slice(&vol_bytes);
    Ok(out)
}

fn decode_staging_record(bytes: &[u8]) -> Option<(String, PathBuf, Option<RecoveryVolumeId>)> {
    let (is_v2, rest) = if let Some(rest) = bytes.strip_prefix(STAGING_RECORD_MAGIC_V2) {
        (true, rest)
    } else {
        (false, bytes.strip_prefix(STAGING_RECORD_MAGIC_V1)?)
    };
    if rest.len() < 4 {
        return None;
    }
    let token_len = u32::from_le_bytes(rest[..4].try_into().ok()?) as usize;
    let rest = &rest[4..];
    if rest.len() < token_len + 4 {
        return None;
    }
    let token = std::str::from_utf8(&rest[..token_len]).ok()?;
    if token.is_empty() {
        return None;
    }
    let rest = &rest[token_len..];
    let path_len = u32::from_le_bytes(rest[..4].try_into().ok()?) as usize;
    let rest = &rest[4..];
    if path_len == 0 || rest.len() < path_len {
        return None;
    }
    let staged_path = decode_path_bytes(&rest[..path_len])?;
    let rest = &rest[path_len..];
    if !is_v2 {
        return rest
            .is_empty()
            .then_some((token.to_string(), staged_path, None));
    }
    if rest.len() < 4 {
        return None;
    }
    let vol_len = u32::from_le_bytes(rest[..4].try_into().ok()?) as usize;
    let vol_bytes = &rest[4..];
    if vol_bytes.len() != vol_len {
        return None;
    }
    let volume = if vol_len == 0 {
        None
    } else {
        decode_recovery_volume_id(vol_bytes)
    };
    Some((token.to_string(), staged_path, volume))
}

pub(crate) fn is_destination_volume_online(
    staged_path: &Path,
    recorded_vol: Option<&RecoveryVolumeId>,
) -> bool {
    let Some(expected) = recorded_vol else {
        return false;
    };
    let Some(parent) = staged_path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return false;
    };
    deepest_existing_dir(parent)
        .and_then(|dir| recovery_volume_id(&dir))
        .is_some_and(|current| &current == expected)
}

pub(crate) fn staging_record_files(data_dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(data_dir) else {
        return Vec::new();
    };
    read.flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with(STAGING_RECORD_PREFIX)
                && name.ends_with(STAGING_RECORD_SUFFIX)
                && entry.file_type().is_ok_and(|t| t.is_file())
        })
        .map(|entry| entry.path())
        .collect()
}

// The owner file goes last: without it a later start cannot tell that the folder is ours
pub(crate) fn remove_staging_dir(dir: &Path) -> io::Result<()> {
    // NotFound must not escape while the folder exists, the callers would drop its record
    let gone = |res: io::Result<()>| match res {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        res => res,
    };
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() == STAGING_OWNER_FILE {
            continue;
        }
        gone(match entry.file_type() {
            Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(entry.path()),
            Ok(_) => std::fs::remove_file(entry.path()),
            Err(err) => Err(err),
        })?;
    }
    // Windows keeps a deleted file on a FAT drive listed until its last handle closes
    for entry in std::fs::read_dir(dir)? {
        if entry?.file_name() != STAGING_OWNER_FILE {
            return Err(io::ErrorKind::DirectoryNotEmpty.into());
        }
    }
    gone(std::fs::remove_file(dir.join(STAGING_OWNER_FILE)))?;
    std::fs::remove_dir(dir)
}

pub(crate) fn reclaim_abandoned_staging_record(record_path: &Path) {
    if ACTIVE_STAGING_RECORDS.lock().unwrap().contains(record_path) {
        return;
    }
    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(record_path)
    {
        Ok(file) => file,
        Err(_) => return,
    };
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) | Err(std::fs::TryLockError::Error(_)) => return,
    }
    if ACTIVE_STAGING_RECORDS.lock().unwrap().contains(record_path) {
        return;
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return;
    }
    let Some((token, staged_path, recorded_vol)) = decode_staging_record(&bytes) else {
        drop(file);
        let _ = std::fs::remove_file(record_path);
        return;
    };
    let name_ok = staged_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(STAGING_PREFIX));
    if !name_ok {
        drop(file);
        let _ = std::fs::remove_file(record_path);
        return;
    }
    let discard_if_online = |file: std::fs::File| {
        if is_destination_volume_online(&staged_path, recorded_vol.as_ref()) {
            drop(file);
            let _ = std::fs::remove_file(record_path);
        }
    };
    match std::fs::symlink_metadata(&staged_path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            discard_if_online(file);
            return;
        }
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => {}
        Ok(_) => {
            discard_if_online(file);
            return;
        }
        Err(_) => return,
    }
    let owner_path = staged_path.join(STAGING_OWNER_FILE);
    match std::fs::symlink_metadata(&owner_path) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_file() => {
            let Ok(owner) = std::fs::read_to_string(&owner_path) else {
                return;
            };
            if owner != token {
                discard_if_online(file);
                return;
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if !is_destination_volume_online(&staged_path, recorded_vol.as_ref()) {
                return;
            }
            let discard = match std::fs::remove_dir(&staged_path) {
                Ok(()) => true,
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                    ) =>
                {
                    true
                }
                Err(_) => false,
            };
            drop(file);
            if discard {
                let _ = std::fs::remove_file(record_path);
            }
            return;
        }
        Ok(_) => {
            discard_if_online(file);
            return;
        }
        Err(_) => return,
    }
    let removed = match remove_staging_dir(&staged_path) {
        Ok(()) => true,
        Err(err) if err.kind() == io::ErrorKind::NotFound => true,
        Err(_) => false,
    };
    drop(file);
    if removed {
        let _ = std::fs::remove_file(record_path);
    }
}

pub(crate) fn register_staging_record(
    records_dir: &Path,
    id: &str,
    seq: u64,
    token: &str,
    staged_path: &Path,
) -> io::Result<(PathBuf, std::fs::File, Option<RecoveryVolumeId>)> {
    std::fs::create_dir_all(records_dir)?;
    let abs_staged = std::fs::canonicalize(staged_path)
        .or_else(|_| std::path::absolute(staged_path))
        .unwrap_or_else(|_| staged_path.to_path_buf());
    let parent_vol = abs_staged.parent().and_then(recovery_volume_id);
    let encoded = encode_staging_record(token, &abs_staged, parent_vol.as_ref())?;
    for attempt in 0u64..1024 {
        let file_name = if attempt == 0 {
            format!("{STAGING_RECORD_PREFIX}{id}-{seq}{STAGING_RECORD_SUFFIX}")
        } else {
            format!("{STAGING_RECORD_PREFIX}{id}-{seq}-{attempt}{STAGING_RECORD_SUFFIX}")
        };
        let record_path = records_dir.join(file_name);
        if !ACTIVE_STAGING_RECORDS
            .lock()
            .unwrap()
            .insert(record_path.clone())
        {
            continue;
        }
        let mut file = match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&record_path)
        {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                ACTIVE_STAGING_RECORDS.lock().unwrap().remove(&record_path);
                continue;
            }
            Err(err) => {
                ACTIVE_STAGING_RECORDS.lock().unwrap().remove(&record_path);
                return Err(err);
            }
        };
        if let Err(err) = file.try_lock().map_err(|lock_err| match lock_err {
            std::fs::TryLockError::WouldBlock => {
                io::Error::new(io::ErrorKind::WouldBlock, "staging record already locked")
            }
            std::fs::TryLockError::Error(io_err) => io_err,
        }) {
            drop(file);
            let _ = std::fs::remove_file(&record_path);
            ACTIVE_STAGING_RECORDS.lock().unwrap().remove(&record_path);
            return Err(err);
        }
        if let Err(err) = file.write_all(&encoded).and_then(|()| file.flush()) {
            drop(file);
            let _ = std::fs::remove_file(&record_path);
            ACTIVE_STAGING_RECORDS.lock().unwrap().remove(&record_path);
            return Err(err);
        }
        return Ok((record_path, file, parent_vol));
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "too many colliding staging records in {}",
            records_dir.display()
        ),
    ))
}

#[cfg(test)]
mod tests;
