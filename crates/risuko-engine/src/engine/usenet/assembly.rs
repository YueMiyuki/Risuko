use std::collections::BTreeMap;
use std::fs::File;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use super::budget::{article_bytes, SizeBudget};
use super::claim::OutputClaim;
use super::sidecar::{
    intact_receipts, manifest_sha256, partial_path, resume_sidecar_path, ResumeSegment,
    ResumeSidecar,
};
use super::yenc::DecodedYencPart;
use crate::engine::task::UsenetTaskSegment;

const CHECKPOINT_BYTES: u64 = 256 * 1024 * 1024;
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(5);

pub(super) struct FileAssembly<'a> {
    claim: OutputClaim,
    segments: Vec<&'a UsenetTaskSegment>,
    listed_bytes: u64,
    fingerprint: String,
    sidecar_path: PathBuf,
    sidecar: ResumeSidecar,
    // None when the output is already whole
    part: Option<Arc<File>>,
    sized_to: Option<u64>,
    occupied: BTreeMap<u64, u64>,
    unavailable: Vec<u32>,
    unsaved_bytes: u64,
    saved_at: Instant,
}

pub(super) struct Assembled {
    pub(super) output: PathBuf,
    pub(super) sidecar_path: PathBuf,
    fingerprint: String,
    pub(super) expected_size: Option<u64>,
    pub(super) unavailable: Vec<u32>,
    pub(super) is_complete: bool,
    _claim: OutputClaim,
}

impl Assembled {
    pub(super) fn part_path(&self) -> PathBuf {
        partial_path(&self.output)
    }

    pub(super) fn source_path(&self) -> PathBuf {
        if self.is_complete {
            self.output.clone()
        } else {
            self.part_path()
        }
    }

    pub(super) async fn mark_repaired(&self) -> Result<(), String> {
        let metadata = tokio::fs::metadata(&self.output)
            .await
            .map_err(|error| format!("read repaired output metadata: {error}"))?;
        if !metadata.is_file() {
            return Err("repaired output is not a regular file".into());
        }
        let mut sidecar = ResumeSidecar::load(&self.sidecar_path, &self.fingerprint).await?;
        sidecar.expected_size = Some(metadata.len());
        sidecar.segment_receipts.clear();
        sidecar.completed_bytes = metadata.len();
        sidecar.repaired = true;
        sidecar.save(&self.sidecar_path).await
    }
}

async fn file_length(path: &Path, what: &str) -> Result<Option<u64>, String> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) if metadata.is_file() => Ok(Some(metadata.len())),
        Ok(_) => Err(format!("{what} is not a regular file")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("read {what} metadata: {error}")),
    }
}

impl<'a> FileAssembly<'a> {
    pub(super) async fn open(
        claim: OutputClaim,
        segments: Vec<&'a UsenetTaskSegment>,
        budget: &mut SizeBudget,
    ) -> Result<Self, String> {
        let output = claim.output.clone();
        let part_path = partial_path(&output);
        let sidecar_path = resume_sidecar_path(&output);
        let listed_bytes = article_bytes(segments.iter().copied())?;
        let fingerprint = manifest_sha256(&segments);
        let sidecar = ResumeSidecar::load(&sidecar_path, &fingerprint).await?;
        if let Some(size) = sidecar.expected_size {
            budget.reserve(size, listed_bytes)?;
        }
        let finished = file_length(&output, "finalized Usenet output").await?;
        let mut assembly = Self {
            claim,
            segments,
            listed_bytes,
            fingerprint,
            sidecar_path,
            sidecar,
            part: None,
            sized_to: None,
            occupied: BTreeMap::new(),
            unavailable: Vec::new(),
            unsaved_bytes: 0,
            saved_at: Instant::now(),
        };
        if let Some(length) = finished {
            if assembly.is_still_finished(&output, length, budget).await? {
                return Ok(assembly);
            }
        }
        assembly.open_part(&part_path, budget).await?;
        Ok(assembly)
    }

    // A finished file that changed goes back to being a part, or makes way for the part
    async fn is_still_finished(
        &mut self,
        output: &Path,
        length: u64,
        budget: &SizeBudget,
    ) -> Result<bool, String> {
        budget.check_file(length)?;
        if self.sidecar.repaired {
            if self.sidecar.expected_size != Some(length) {
                return Err("repaired Usenet output does not match its resume metadata".into());
            }
            return Ok(true);
        }
        self.check_receipts(output, budget).await?;
        if self.is_covered(length) {
            return Ok(true);
        }
        let part_path = partial_path(output);
        if file_length(&part_path, "assembled part").await?.is_some() {
            tokio::fs::remove_file(output)
                .await
                .map_err(|error| format!("discard uncommitted Usenet output: {error}"))?;
            return Ok(false);
        }
        // Cutting off what was added would lose it
        let has_grown = self.sidecar.expected_size.is_none_or(|size| length > size);
        if has_grown || self.sidecar.segment_receipts.is_empty() {
            return Err(
                "finalized Usenet output does not match its resume receipts and has no resumable part"
                    .into(),
            );
        }
        // Still this task's file, but a repair or another program changed a part of it
        tokio::fs::rename(output, &part_path)
            .await
            .map_err(|error| format!("reopen changed Usenet output: {error}"))?;
        Ok(false)
    }

    async fn open_part(&mut self, path: &Path, budget: &SizeBudget) -> Result<(), String> {
        self.sidecar.repaired = false;
        let had_size = self.sidecar.expected_size;
        self.check_receipts(path, budget).await?;
        let owned = path.to_path_buf();
        let file = tokio::task::spawn_blocking(move || {
            if let Some(parent) = owned.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&owned)
        })
        .await
        .map_err(|error| format!("open assembled part: {error}"))?
        .map_err(|error| format!("open assembled part: {error}"))?;
        self.part = Some(Arc::new(file));
        self.occupied = (self.sidecar.segment_receipts.values())
            .map(|receipt| (receipt.offset, receipt.offset + receipt.length))
            .collect();
        if let Some(size) = had_size {
            self.resize(size, budget).await?;
        }
        Ok(())
    }

    async fn check_receipts(&mut self, path: &Path, budget: &SizeBudget) -> Result<(), String> {
        let length = file_length(path, "assembled part").await?;
        let receipts = std::mem::take(&mut self.sidecar.segment_receipts);
        self.sidecar.completed_bytes = 0;
        let Some(length) = length else {
            return Ok(());
        };
        budget.check_file(length)?;
        let path = path.to_path_buf();
        let receipts =
            tokio::task::spawn_blocking(move || intact_receipts(&path, receipts, length))
                .await
                .map_err(|error| format!("resume validation worker failed: {error}"))?
                .map_err(|error| format!("read assembled part for validation: {error}"))?;
        self.sidecar.completed_bytes = receipts.values().map(|receipt| receipt.length).sum();
        self.sidecar.segment_receipts = receipts;
        Ok(())
    }

    fn is_covered(&self, length: u64) -> bool {
        let receipts = &self.sidecar.segment_receipts;
        if self.sidecar.expected_size != Some(length)
            || receipts.len() != self.segments.len()
            || !self
                .segments
                .iter()
                .all(|s| receipts.contains_key(&s.number))
        {
            return false;
        }
        let mut ranges: Vec<_> = receipts.values().map(|r| (r.offset, r.length)).collect();
        ranges.sort_unstable();
        let end = ranges.iter().try_fold(0u64, |covered, &(offset, length)| {
            (offset == covered).then_some(covered + length)
        });
        end == Some(length)
    }

    pub(super) fn output(&self) -> &Path {
        &self.claim.output
    }

    pub(super) fn missing(&self) -> Vec<&'a UsenetTaskSegment> {
        if self.part.is_none() {
            return Vec::new();
        }
        (self.segments.iter().copied())
            .filter(|s| !self.sidecar.segment_receipts.contains_key(&s.number))
            .collect()
    }

    pub(super) fn restored_bytes(&self) -> u64 {
        let is_whole = self.part.is_none();
        (self.segments.iter())
            .filter(|s| is_whole || self.sidecar.segment_receipts.contains_key(&s.number))
            .fold(0, |total, segment| total.saturating_add(segment.bytes))
    }

    pub(super) fn miss(&mut self, segment: &UsenetTaskSegment) {
        self.unavailable.push(segment.number);
    }

    fn place(&mut self, part: &DecodedYencPart, budget: &mut SizeBudget) -> Result<u64, String> {
        if self.segments.len() > 1 && !part.has_explicit_range {
            return Err("multipart NZB file has yEnc data without =ypart offsets".into());
        }
        if self.segments.len() > 1 && part.file_size.is_none() {
            return Err("multipart NZB file has yEnc data without a declared total size".into());
        }
        let Range { start, end } = part.range;
        if end.checked_sub(start) != Some(part.data.len() as u64) {
            return Err("yEnc part range does not match the decoded payload".into());
        }
        budget.check_file(end.max(part.file_size.unwrap_or(0)))?;
        let size = match (self.sidecar.expected_size, part.file_size) {
            (Some(known), Some(size)) if known != size => {
                return Err("yEnc parts disagree about total file size".into());
            }
            (Some(known), _) => known,
            (None, size) => {
                let is_only_part = self.segments.len() == 1 && start == 0;
                let size = size
                    .or(is_only_part.then_some(end))
                    .ok_or("yEnc file size is ambiguous without a declared total size")?;
                budget.reserve(size, self.listed_bytes)?;
                self.sidecar.expected_size = Some(size);
                size
            }
        };
        if end > size {
            return Err("yEnc part exceeds the assembled file size".into());
        }
        let before = self.occupied.range(..=start).next_back();
        let after = self.occupied.range(start..).next();
        if before.is_some_and(|(_, &other_end)| other_end > start)
            || after.is_some_and(|(&other_start, _)| other_start < end)
        {
            return Err("yEnc part overlaps a completed segment".into());
        }
        Ok(size)
    }

    async fn resize(&mut self, size: u64, budget: &SizeBudget) -> Result<(), String> {
        let Some(file) = self.part.clone().filter(|_| self.sized_to != Some(size)) else {
            return Ok(());
        };
        budget.check_file(size)?;
        let directory = self.claim.output.parent().map(Path::to_path_buf);
        tokio::task::spawn_blocking(move || {
            let length = file
                .metadata()
                .map_err(|error| format!("read assembled part metadata: {error}"))?
                .len();
            let free = directory.and_then(|d| risuko_util::available_space(&d).ok());
            if free.is_some_and(|free| size.saturating_sub(length) > free) {
                return Err(format!(
                    "not enough free space to assemble a {size}-byte file"
                ));
            }
            file.set_len(size)
                .map_err(|error| format!("size assembled part: {error}"))
        })
        .await
        .map_err(|error| format!("size assembled part: {error}"))??;
        self.sized_to = Some(size);
        Ok(())
    }

    pub(super) async fn write(
        &mut self,
        segment: &UsenetTaskSegment,
        part: DecodedYencPart,
        budget: &mut SizeBudget,
    ) -> Result<(), String> {
        let size = self.place(&part, budget)?;
        self.resize(size, budget).await?;
        let Some(file) = self.part.clone() else {
            return Ok(());
        };
        let Range { start, end } = part.range;
        let data = part.data;
        let sha256 = tokio::task::spawn_blocking(move || {
            let digest = hex::encode(Sha256::digest(&data));
            risuko_util::pwrite_all(&file, start, &data).map(|()| digest)
        })
        .await
        .map_err(|error| format!("write assembled part: {error}"))?
        .map_err(|error| format!("write assembled part: {error}"))?;
        let length = end - start;
        self.occupied.insert(start, end);
        self.sidecar.completed_bytes += length;
        self.sidecar.segment_receipts.insert(
            segment.number,
            ResumeSegment {
                offset: start,
                length,
                sha256,
            },
        );
        self.unsaved_bytes += length;
        if self.unsaved_bytes >= CHECKPOINT_BYTES || self.saved_at.elapsed() >= CHECKPOINT_INTERVAL
        {
            self.checkpoint(false).await?;
        }
        Ok(())
    }

    // Data before receipts, so that a receipt never stands for bytes that were lost
    pub(super) async fn checkpoint(&mut self, is_final: bool) -> Result<(), String> {
        let Some(file) = self.part.clone() else {
            return Ok(());
        };
        tokio::task::spawn_blocking(move || {
            if is_final {
                risuko_util::sync_all(&file)
            } else {
                risuko_util::sync_data(&file)
            }
        })
        .await
        .map_err(|error| format!("flush assembled part: {error}"))?
        .map_err(|error| format!("flush assembled part: {error}"))?;
        self.sidecar.save(&self.sidecar_path).await?;
        self.unsaved_bytes = 0;
        self.saved_at = Instant::now();
        Ok(())
    }

    pub(super) async fn finish(mut self) -> Result<Assembled, String> {
        let is_complete = if self.part.is_none() {
            true
        } else {
            self.checkpoint(true).await?;
            self.part = None;
            let part_path = partial_path(&self.claim.output);
            let length = file_length(&part_path, "assembled part")
                .await?
                .unwrap_or(0);
            let is_covered = self.is_covered(length);
            if is_covered {
                tokio::fs::rename(&part_path, &self.claim.output)
                    .await
                    .map_err(|error| format!("finalize assembled file: {error}"))?;
            }
            is_covered
        };
        self.unavailable.sort_unstable();
        if is_complete {
            self.claim.release_lock();
        }
        Ok(Assembled {
            output: self.claim.output.clone(),
            sidecar_path: self.sidecar_path,
            fingerprint: self.fingerprint,
            expected_size: self.sidecar.expected_size,
            unavailable: self.unavailable,
            is_complete,
            _claim: self.claim,
        })
    }
}

#[cfg(test)]
mod tests;
