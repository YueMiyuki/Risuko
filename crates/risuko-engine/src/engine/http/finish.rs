use std::fs;
use std::path::{Path, PathBuf};

use super::sidecar;
use super::PART_SUFFIX;
use crate::engine::resume_meta;
use crate::engine::util::{is_cross_device_error, reserve_unique_path};

pub(in crate::engine) fn relocate_partial(from: &Path, to: &Path) -> Result<bool, String> {
    let has_moved = move_part(from, to, sidecar::path)?;
    if has_moved {
        resume_meta::relocate(from, to);
    }
    Ok(has_moved)
}

// Moves a partial and the record beside it, unless one of them is already there
pub(in crate::engine) fn move_part(
    from: &Path,
    to: &Path,
    record_of: fn(&Path) -> PathBuf,
) -> Result<bool, String> {
    if !from.exists() {
        return Ok(false);
    }
    let (old_record, new_record) = (record_of(from), record_of(to));
    if let Some(taken) = [to, &new_record].into_iter().find(|path| path.exists()) {
        return Err(format!(
            "Cannot relocate partial: destination already exists ({})",
            taken.display()
        ));
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create destination dir {}: {e}", parent.display()))?;
    }
    relocate_file_pair(from, to, &old_record, &new_record)?;
    Ok(true)
}

pub(in crate::engine) fn sync_directory(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        let directory = fs::File::open(path)
            .map_err(|e| format!("Failed to open {} for sync: {e}", path.display()))?;
        risuko_util::sync_all(&directory)
            .map_err(|e| format!("Failed to sync directory {}: {e}", path.display()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

fn copy_file_durable(src: &Path, dst: &Path, what: &str) -> Result<(), String> {
    fs::copy(src, dst).map_err(|e| {
        format!(
            "Failed to copy {what} {} -> {}: {e}",
            src.display(),
            dst.display()
        )
    })?;
    risuko_util::sync_path(dst).map_err(|e| format!("Failed to sync {}: {e}", dst.display()))
}

pub(in crate::engine) fn relocate_file_pair(
    old_part: &Path,
    new_part: &Path,
    old_meta: &Path,
    new_meta: &Path,
) -> Result<(), String> {
    let meta_exists = old_meta.exists();
    match fs::rename(old_part, new_part) {
        Ok(()) => {
            if meta_exists {
                if let Err(e) = fs::rename(old_meta, new_meta) {
                    let _ = fs::rename(new_part, old_part);
                    return Err(format!(
                        "Failed to move chunk meta {}: {e}",
                        old_meta.display()
                    ));
                }
            }
            Ok(())
        }
        Err(e) if is_cross_device_error(&e) => {
            copy_file_durable(old_part, new_part, "partial").inspect_err(|_| {
                let _ = fs::remove_file(new_part);
            })?;
            if meta_exists {
                if let Err(meta_err) = copy_file_durable(old_meta, new_meta, "chunk meta") {
                    let _ = fs::remove_file(new_meta);
                    let _ = fs::remove_file(new_part);
                    return Err(meta_err);
                }
            }
            if let Some(parent) = new_part.parent() {
                if let Err(e) = sync_directory(parent) {
                    let _ = fs::remove_file(new_part);
                    if meta_exists {
                        let _ = fs::remove_file(new_meta);
                    }
                    return Err(e);
                }
            }
            if let Err(e) = fs::remove_file(old_part) {
                tracing::warn!(
                    "Failed to remove source partial {}: {e}",
                    old_part.display()
                );
            }
            if meta_exists {
                if let Err(e) = fs::remove_file(old_meta) {
                    tracing::warn!(
                        "Failed to remove source chunk meta {}: {e}",
                        old_meta.display()
                    );
                }
            }
            Ok(())
        }
        Err(e) => Err(format!(
            "Failed to move partial {}: {e}",
            old_part.display()
        )),
    }
}

pub(super) fn finalize(
    part_path: &Path,
    filename: &str,
    dir_path: &Path,
    can_auto_rename: bool,
) -> Result<PathBuf, String> {
    let name = filename.strip_suffix(PART_SUFFIX).unwrap_or(filename);
    let target = if can_auto_rename {
        reserve_unique_path(dir_path, name)?
    } else {
        dir_path.join(name)
    };
    if let Err(e) = fs::rename(part_path, &target) {
        if can_auto_rename {
            let _ = fs::remove_file(&target);
        }
        return Err(format!("Failed to rename: {e}"));
    }
    Ok(target)
}

pub(super) fn apply_remote_file_time(path: &Path, last_modified_str: &str) {
    if let Some(time) = parse_http_date(last_modified_str) {
        if let Err(e) = set_file_mtime(path, time) {
            tracing::warn!("Failed to set remote file time on {}: {e}", path.display());
        } else {
            tracing::info!(
                "Set remote file time on {}: {last_modified_str}",
                path.display()
            );
        }
    } else {
        tracing::warn!("Could not parse Last-Modified header: {last_modified_str}");
    }
}

fn parse_http_date(s: &str) -> Option<std::time::SystemTime> {
    httpdate::parse_http_date(s.trim()).ok()
}

fn set_file_mtime(path: &Path, time: std::time::SystemTime) -> std::io::Result<()> {
    let times = fs::FileTimes::new().set_modified(time);

    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x02000000;
        fs::OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?
    };

    #[cfg(not(windows))]
    let file = fs::File::open(path).or_else(|_| fs::OpenOptions::new().write(true).open(path))?;

    file.set_times(times)
}

#[cfg(test)]
mod tests;
