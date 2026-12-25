use std::fs;
use std::path::{Path, PathBuf};

use crate::engine::job::Job;
use crate::engine::part_claim::{claim_or_rename, PartClaim};
use crate::engine::util::{reserve_unique_path, safe_filename};

const PART_SUFFIX: &str = ".part";

pub(super) struct Output {
    pub filename: String,
    pub part_path: PathBuf,
    auto_rename: bool,
    _claim: PartClaim,
}

pub(super) async fn claim(job: &Job, remote_path: &str) -> Result<Output, String> {
    let dir = Path::new(&job.dir);
    fs::create_dir_all(dir).map_err(|e| format!("Failed to create dir: {e}"))?;
    let mut filename = filename(remote_path, &job.out);
    let mut part_path = part_path(dir, &filename);
    let auto_rename = job.options.get_bool("auto-file-renaming").unwrap_or(true);
    let (claim, renamed) = claim_or_rename(
        dir,
        &filename,
        &part_path,
        &job.reserved_parts,
        auto_rename,
        &job.cancel,
    )
    .await?;
    if let Some(renamed) = renamed {
        *job.taken_name.lock() = Some(renamed.filename.clone());
        filename = renamed.filename;
        part_path = renamed.part_path;
    }
    Ok(Output {
        filename,
        part_path,
        auto_rename,
        _claim: claim,
    })
}

impl Output {
    pub fn finalize(&self, dir: &Path) -> Result<PathBuf, String> {
        let name = self
            .filename
            .strip_suffix(PART_SUFFIX)
            .unwrap_or(&self.filename);
        let target = if self.auto_rename {
            reserve_unique_path(dir, name)?
        } else {
            dir.join(name)
        };
        if self.part_path != target {
            if let Err(e) = fs::rename(&self.part_path, &target) {
                if self.auto_rename {
                    let _ = fs::remove_file(&target);
                }
                return Err(format!("Failed to rename: {e}"));
            }
        }
        Ok(target)
    }
}

pub(super) fn part_path(dir: &Path, filename: &str) -> PathBuf {
    if filename.ends_with(PART_SUFFIX) {
        dir.join(filename)
    } else {
        dir.join(format!("{filename}{PART_SUFFIX}"))
    }
}

pub(super) fn filename(remote_path: &str, out: &str) -> String {
    let basename = remote_path.trim_end_matches('/').rsplit_once('/');
    let raw = match basename {
        _ if !out.is_empty() => out,
        Some((_, name)) if !name.is_empty() => name,
        _ => "download",
    };
    safe_filename(raw, "download")
}

#[cfg(test)]
mod tests;
