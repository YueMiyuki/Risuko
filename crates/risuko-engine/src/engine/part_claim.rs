mod used;

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use risuko_util::sync::Mutex;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::part_file::PART_SUFFIX;

pub use used::{DeletedDownload, DeletedTasks, PathClaims, UsedPaths};

const PART_CLAIM_WAIT: Duration = Duration::from_secs(5);
const MAX_NUMBERED_NAMES: u32 = 1000;

pub(crate) struct PartClaim(PathBuf);

// Adc, Gnutella, G2 and Soulseek name the partial after the link, whatever the file is called
pub(crate) fn swarm_partial_path(uri: &str, dir: &str) -> Option<PathBuf> {
    if super::adc::is_adc_uri(uri) {
        super::adc::download::partial_path_for_uri(uri, dir)
    } else if super::slsk::is_slsk_uri(uri) {
        super::slsk::partial_path_for_uri(uri, dir)
    } else {
        super::gnutella::download::partial_path_for_uri(uri, dir)
    }
}

fn strip_part(s: &str) -> Option<&str> {
    #[cfg(any(target_os = "macos", target_os = "android", windows))]
    let stem = {
        let cut = s.len().checked_sub(PART_SUFFIX.len())?;
        s.get(cut..)
            .filter(|tail| tail.eq_ignore_ascii_case(PART_SUFFIX))
            .map(|_| &s[..cut])
    };
    #[cfg(not(any(target_os = "macos", target_os = "android", windows)))]
    let stem = s.strip_suffix(PART_SUFFIX);
    stem.filter(|stem| !stem.is_empty() && !stem.ends_with(['/', '\\']))
}

static ACTIVE_PARTS: LazyLock<Mutex<HashMap<PathBuf, CancellationToken>>> =
    LazyLock::new(Default::default);
static RELEASED: Notify = Notify::const_new();

pub fn is_part_claimed(path: &Path) -> bool {
    let key = normalized_path_key(path);
    ACTIVE_PARTS.lock().contains_key(&key)
}

pub fn is_part_claimed_within(folder: &Path) -> bool {
    let key = normalized_path_key(folder);
    ACTIVE_PARTS.lock().keys().any(|p| p.starts_with(&key))
}

pub(crate) fn fold_component(name: &OsStr) -> OsString {
    #[cfg(any(target_os = "macos", target_os = "android", windows))]
    {
        OsString::from(name.to_string_lossy().to_lowercase())
    }
    #[cfg(not(any(target_os = "macos", target_os = "android", windows)))]
    {
        name.to_os_string()
    }
}

pub(crate) fn lexically_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::Prefix(p) => out.push(p.as_os_str()),
            std::path::Component::RootDir => out.push(comp.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => match out.components().next_back() {
                Some(std::path::Component::Normal(_)) => {
                    out.pop();
                }
                Some(std::path::Component::RootDir | std::path::Component::Prefix(_)) => {}
                _ => out.push(comp.as_os_str()),
            },
            std::path::Component::Normal(name) => out.push(fold_component(name)),
        }
    }
    out
}

pub(crate) fn normalized_path_key(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut existing = path;
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            return lexically_normalize(path);
        };
        missing.push(name);
        let Some(parent) = existing.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return lexically_normalize(path);
        };
        existing = parent;
    }
    let mut full = existing
        .canonicalize()
        .unwrap_or_else(|_| existing.to_path_buf());
    for part in missing.into_iter().rev() {
        full.push(part);
    }
    lexically_normalize(&full)
}

enum ClaimConflict {
    Running(String),
    Stopping(String),
}

impl ClaimConflict {
    fn into_message(self) -> String {
        match self {
            Self::Running(msg) | Self::Stopping(msg) => msg,
        }
    }
}

impl PartClaim {
    #[cfg(test)]
    pub(crate) fn acquire(path: &Path) -> Result<Self, String> {
        Self::acquire_for(path, &CancellationToken::new())
    }

    fn try_acquire_for(path: &Path, holder: &CancellationToken) -> Result<Self, ClaimConflict> {
        let key = normalized_path_key(path);
        let mut active = ACTIVE_PARTS.lock();
        if let Some(existing) = active.get(&key) {
            let msg = format!(
                "Another active download is already writing {}",
                path.display()
            );
            return Err(if existing.is_cancelled() {
                ClaimConflict::Stopping(msg)
            } else {
                ClaimConflict::Running(msg)
            });
        }
        active.insert(key.clone(), holder.clone());
        Ok(Self(key))
    }

    fn acquire_for(path: &Path, holder: &CancellationToken) -> Result<Self, String> {
        Self::try_acquire_for(path, holder).map_err(ClaimConflict::into_message)
    }
}

impl Drop for PartClaim {
    fn drop(&mut self) {
        ACTIVE_PARTS.lock().remove(&self.0);
        RELEASED.notify_waiters();
    }
}

pub(crate) struct RenamedPart {
    pub filename: String,
    pub part_path: PathBuf,
}

pub(crate) fn is_reserved(reserved: &[String], path: &Path) -> bool {
    let target = normalized_path_key(path);
    let mut keys = reserved
        .iter()
        .map(|part| normalized_path_key(Path::new(part)));
    keys.any(|key| key == target)
}

async fn claim_part_inner(
    part_path: &Path,
    cancel_token: &CancellationToken,
    wait_for_running: bool,
) -> Result<PartClaim, String> {
    let deadline = tokio::time::Instant::now() + PART_CLAIM_WAIT;
    loop {
        let released = RELEASED.notified();
        tokio::pin!(released);
        // Registered before looking, so that a release in between is not missed
        released.as_mut().enable();
        let conflict = match PartClaim::try_acquire_for(part_path, cancel_token) {
            Ok(claim) => return Ok(claim),
            Err(ClaimConflict::Running(e)) if !wait_for_running => return Err(e),
            Err(conflict) => conflict.into_message(),
        };
        let released = tokio::time::timeout_at(deadline, released);
        if !matches!(
            cancel_token.run_until_cancelled(released).await,
            Some(Ok(()))
        ) {
            return Err(conflict);
        }
    }
}

pub(crate) async fn claim_part(
    part_path: &Path,
    cancel_token: &CancellationToken,
) -> Result<PartClaim, String> {
    claim_part_inner(part_path, cancel_token, true).await
}

fn claim_numbered_part(
    dir_path: &Path,
    filename: &str,
    holder: &CancellationToken,
) -> Option<(RenamedPart, PartClaim)> {
    let name = strip_part(filename).unwrap_or(filename);
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    };
    (1..=MAX_NUMBERED_NAMES).find_map(|n| {
        let numbered = format!("{stem}.{n}{ext}");
        let part_path = dir_path.join(format!("{numbered}{PART_SUFFIX}"));
        if part_path.exists() || dir_path.join(&numbered).exists() {
            return None;
        }
        let claim = PartClaim::acquire_for(&part_path, holder).ok()?;
        Some((
            RenamedPart {
                filename: numbered,
                part_path,
            },
            claim,
        ))
    })
}

pub(crate) async fn claim_or_rename(
    dir_path: &Path,
    filename: &str,
    part_path: &Path,
    reserved: &[String],
    auto_rename: bool,
    cancel_token: &CancellationToken,
) -> Result<(PartClaim, Option<RenamedPart>), String> {
    let claimed = if part_path.exists() && is_reserved(reserved, part_path) {
        Err(format!(
            "{} belongs to another unfinished download",
            part_path.display()
        ))
    } else {
        claim_part_inner(part_path, cancel_token, !auto_rename).await
    };
    match claimed {
        Ok(claim) => Ok((claim, None)),
        Err(e) if !auto_rename || cancel_token.is_cancelled() => Err(e),
        Err(e) => {
            let (renamed, claim) =
                claim_numbered_part(dir_path, filename, cancel_token).ok_or(e)?;
            tracing::info!(
                "{filename:?} is being written by another download, saving as {:?}",
                renamed.filename
            );
            Ok((claim, Some(renamed)))
        }
    }
}

#[cfg(test)]
mod tests;
