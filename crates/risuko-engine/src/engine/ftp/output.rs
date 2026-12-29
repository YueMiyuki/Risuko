use std::fs;
use std::path::{Path, PathBuf};

use crate::engine::job::Job;
use crate::engine::part_claim::{claim_or_rename, PartClaim};
use crate::engine::part_file::{finalize, part_path};
use crate::engine::util::safe_filename;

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
        finalize(&self.part_path, &self.filename, dir, self.auto_rename)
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
