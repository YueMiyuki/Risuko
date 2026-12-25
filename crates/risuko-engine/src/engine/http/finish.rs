use std::fs;
use std::path::{Path, PathBuf};

use super::names::{part_path, sanitize_filename};
use super::sidecar;
use super::PART_SUFFIX;
use crate::engine::resume_meta;
use crate::engine::util::{is_cross_device_error, reserve_unique_path};

pub fn relocate_partial(
    old_dir: &str,
    old_out: &str,
    new_dir: &str,
    new_out: &str,
) -> Result<bool, String> {
    if old_out.trim().is_empty() || new_out.trim().is_empty() {
        return Err("Cannot relocate partial: output name is empty".to_string());
    }
    if old_dir == new_dir && old_out == new_out {
        return Ok(false);
    }
    let old_part = part_path(Path::new(old_dir), &sanitize_filename(old_out));
    let new_part = part_path(Path::new(new_dir), &sanitize_filename(new_out));
    if !old_part.exists() {
        return Ok(false);
    }
    if old_part == new_part {
        return Ok(true);
    }
    let old_meta = sidecar::path(&old_part);
    let new_meta = sidecar::path(&new_part);
    if new_part.exists() || new_meta.exists() {
        let dest = if new_part.exists() {
            new_part.display().to_string()
        } else {
            new_meta.display().to_string()
        };
        return Err(format!(
            "Cannot relocate partial: destination already exists ({dest})"
        ));
    }
    if let Some(parent) = new_part.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create destination dir {}: {e}", parent.display()))?;
    }
    relocate_file_pair(&old_part, &new_part, &old_meta, &new_meta)?;
    resume_meta::relocate(&old_part, &new_part);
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
