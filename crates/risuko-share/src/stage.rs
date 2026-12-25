use crate::util::unique_name;
use anyhow::{Context as _, Result};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) const STAGE_PREFIX: &str = ".risuko-share-stage-";
const RECORD_PREFIX: &str = "stage-";
const RECORD_SUFFIX: &str = ".meta";
// A folder that stays missing this long was deleted, not on a drive that is away
const RECORD_LIFETIME: Duration = Duration::from_secs(30 * 24 * 60 * 60);
// A record this young may still be waiting for its first write
const EMPTY_RECORD_GRACE: Duration = Duration::from_secs(24 * 60 * 60);

// A hidden folder that received files wait in until they are complete. A locked record of it
// lives in the data folder, so a later run finds it after a crash
pub(crate) struct Stage {
    pub dir: PathBuf,
    // Recorded and removed by this path, so that a retargeted link cannot redirect either
    canonical: PathBuf,
    record: PathBuf,
    _lock: File,
}

impl Stage {
    pub fn create(parent: &Path, records_dir: &Path) -> io::Result<Self> {
        let name = format!("{STAGE_PREFIX}{}", unique_name());
        let dir = parent.join(&name);
        // Some drives of a mapped network share have no canonical path on Windows
        let canonical = std::fs::canonicalize(parent).or_else(|_| std::path::absolute(parent))?;
        let canonical = canonical.join(&name);
        std::fs::create_dir_all(records_dir)?;
        let record = records_dir.join(format!("{RECORD_PREFIX}{}{RECORD_SUFFIX}", unique_name()));
        let mut file = File::create_new(&record)?;
        let created = file
            .try_lock()
            .map_err(io::Error::from)
            .and_then(|()| file.write_all(&encode_path(&canonical)))
            .and_then(|()| create_private_dir(&dir));
        if let Err(err) = created {
            let _ = std::fs::remove_file(&record);
            return Err(err);
        }
        let stage = Self {
            dir,
            canonical,
            record,
            _lock: file,
        };
        probe_noreplace(&stage.dir)?;
        Ok(stage)
    }

    pub fn file(&self, index: usize) -> PathBuf {
        self.dir.join(index.to_string())
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        // When it cannot be removed now, the record stays and the next run tries again
        if std::fs::remove_dir_all(&self.canonical).is_ok() {
            let _ = std::fs::remove_file(&self.record);
        }
    }
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir(dir)
}

#[cfg(unix)]
fn volume(dir: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(dir).ok().map(|meta| meta.dev())
}

#[cfg(not(unix))]
fn volume(_dir: &Path) -> Option<u64> {
    None
}

// The stages of one receive: one in the destination, and one per other drive mounted inside it
pub(crate) struct Stages {
    dest_dir: PathBuf,
    records_dir: PathBuf,
    by_volume: HashMap<Option<u64>, Stage>,
}

impl Stages {
    pub fn new(dest_dir: &Path, records_dir: &Path) -> Self {
        Self {
            dest_dir: dest_dir.to_path_buf(),
            records_dir: records_dir.to_path_buf(),
            by_volume: HashMap::new(),
        }
    }

    // Returns a staging path for each target, on the target's drive where that can be told
    pub async fn place(&mut self, targets: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
        let mut stages = Self::new(&self.dest_dir, &self.records_dir);
        stages.by_volume = std::mem::take(&mut self.by_volume);
        let (stages, placed) = tokio::task::spawn_blocking(move || {
            let placed: io::Result<Vec<PathBuf>> = targets
                .iter()
                .enumerate()
                .map(|(index, target)| stages.stage_for(target).map(|stage| stage.file(index)))
                .collect();
            (stages, placed)
        })
        .await
        .context("staging directory creation task failed")?;
        *self = stages;
        placed.context("failed to create staging directory")
    }

    fn stage_for(&mut self, target: &Path) -> io::Result<&Stage> {
        let existing = target
            .ancestors()
            .skip(1)
            .find(|it| it.is_dir())
            .unwrap_or(&self.dest_dir);
        let volume_of_target = volume(existing);
        match self.by_volume.entry(volume_of_target) {
            std::collections::hash_map::Entry::Occupied(stage) => Ok(stage.into_mut()),
            std::collections::hash_map::Entry::Vacant(slot) => {
                let is_beside_dest = volume(&self.dest_dir) == volume_of_target;
                let parent = if is_beside_dest {
                    &self.dest_dir
                } else {
                    existing
                };
                // The destination itself may be read only while a folder inside it is not
                let stage = Stage::create(parent, &self.records_dir)
                    .or_else(|_| Stage::create(existing, &self.records_dir))?;
                Ok(slot.insert(stage))
            }
        }
    }

    pub async fn remove(self) {
        let _ = tokio::task::spawn_blocking(move || drop(self)).await;
    }
}

pub(crate) fn is_taken(err: &io::Error, path: &Path) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::AlreadyExists | io::ErrorKind::IsADirectory
    ) || (err.kind() == io::ErrorKind::PermissionDenied && std::fs::symlink_metadata(path).is_ok())
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "linux",
    target_os = "android"
))]
fn c_path(path: &Path) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    Ok(std::ffi::CString::new(path.as_os_str().as_bytes())?)
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (c_path(from)?, c_path(to)?);
    // SAFETY: both are NUL-terminated paths that outlive the call
    let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    // Not in libc for every Android target
    const RENAME_NOREPLACE: libc::c_uint = 1;
    let (from, to) = (c_path(from)?, c_path(to)?);
    // SAFETY: both are NUL-terminated paths that outlive the syscall
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    let wide =
        |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain(Some(0)).collect() };
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both are NUL-terminated UTF-16 paths that outlive the call
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "linux",
    target_os = "android",
    windows
)))]
pub(crate) fn rename_noreplace(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

// A file system that can do neither is refused before anything is downloaded
fn probe_noreplace(dir: &Path) -> io::Result<()> {
    let from = dir.join(".probe-src");
    let to = dir.join(".probe-dst");
    File::create_new(&from)?;
    let probed = std::fs::hard_link(&from, &to).or_else(|_| rename_noreplace(&from, &to));
    let _ = std::fs::remove_file(&from);
    let _ = std::fs::remove_file(&to);
    probed.map_err(|err| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "destination filesystem does not support atomic no-replace publication in {}: {err}",
                dir.display()
            ),
        )
    })
}

#[cfg(not(windows))]
fn encode_path(path: &Path) -> Vec<u8> {
    path.as_os_str().as_encoded_bytes().to_vec()
}

#[cfg(windows)]
fn encode_path(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(unix)]
fn decode_path(bytes: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    Some(std::ffi::OsStr::from_bytes(bytes).into())
}

#[cfg(windows)]
fn decode_path(bytes: &[u8]) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let (pairs, rest) = bytes.as_chunks::<2>();
    let wide: Vec<u16> = pairs.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
    rest.is_empty()
        .then(|| std::ffi::OsString::from_wide(&wide).into())
}

#[cfg(not(any(unix, windows)))]
fn decode_path(bytes: &[u8]) -> Option<PathBuf> {
    std::str::from_utf8(bytes).ok().map(PathBuf::from)
}

// A record is the folder's path. Version 2.1.0 wrote a header, a token and more around it
fn recorded_path(record: &[u8]) -> Option<PathBuf> {
    let path = match record
        .strip_prefix(b"RSHS1\0")
        .or_else(|| record.strip_prefix(b"RSHS2\0"))
    {
        Some(rest) => {
            let (_token, rest) = sized_field(rest)?;
            sized_field(rest)?.0
        }
        None => record,
    };
    let path = decode_path(path)?;
    let is_stage = path
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with(STAGE_PREFIX));
    is_stage.then_some(path)
}

fn sized_field(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let (length, rest) = bytes.split_first_chunk::<4>()?;
    let length = u32::from_le_bytes(*length) as usize;
    (length <= rest.len()).then(|| rest.split_at(length))
}

pub(crate) fn records(data_dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(data_dir) else {
        return Vec::new();
    };
    read.flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with(RECORD_PREFIX)
                && name.ends_with(RECORD_SUFFIX)
                && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
        .map(|entry| entry.path())
        .collect()
}

// Removes the folder of a run that did not get to it itself
pub(crate) fn recover(record: &Path) {
    let Ok(mut file) = File::options().read(true).write(true).open(record) else {
        return;
    };
    // Locked means the receive it belongs to is still running
    if file.try_lock().is_err() {
        return;
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return;
    }
    let is_older_than = |age| {
        let modified = file.metadata().and_then(|meta| meta.modified());
        modified.is_ok_and(|at| at.elapsed().is_ok_and(|elapsed| elapsed > age))
    };
    let is_done = match recorded_path(&bytes) {
        None => !bytes.is_empty() || is_older_than(EMPTY_RECORD_GRACE),
        Some(dir) => match std::fs::symlink_metadata(&dir) {
            Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(&dir).is_ok(),
            Ok(_) => true,
            Err(err) => err.kind() == io::ErrorKind::NotFound && is_older_than(RECORD_LIFETIME),
        },
    };
    drop(file);
    if is_done {
        let _ = std::fs::remove_file(record);
    }
}

#[cfg(test)]
mod tests;
