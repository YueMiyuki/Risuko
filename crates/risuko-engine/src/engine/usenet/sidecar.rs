use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::engine::task::UsenetTaskSegment;
use crate::traits::write_file_atomically;

const RESUME_VERSION: u8 = 2;
const HASH_BUFFER_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct ResumeSegment {
    pub offset: u64,
    pub length: u64,
    pub sha256: String,
}

// The resume file next to an output, as 2.1.0 wrote it
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct ResumeSidecar {
    pub version: u8,
    pub manifest_sha256: String,
    #[serde(default)]
    pub segment_receipts: BTreeMap<u32, ResumeSegment>,
    pub completed_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_size: Option<u64>,
    // A repaired file is known by its size alone
    #[serde(default)]
    pub repaired: bool,
}

impl ResumeSidecar {
    pub(super) fn new(manifest_sha256: String) -> Self {
        Self {
            version: RESUME_VERSION,
            manifest_sha256,
            segment_receipts: BTreeMap::new(),
            completed_bytes: 0,
            expected_size: None,
            repaired: false,
        }
    }

    // None when the bytes are no resume file at all
    pub(super) fn parse(bytes: &[u8]) -> Option<Self> {
        serde_json::from_slice(bytes).ok()
    }

    pub(super) fn belongs_to(&self, manifest_sha256: &str) -> bool {
        self.version == RESUME_VERSION && self.manifest_sha256 == manifest_sha256
    }

    pub(super) async fn load(path: &Path, manifest_sha256: &str) -> Result<Self, String> {
        let stored = match tokio::fs::read(path).await {
            Ok(bytes) => Self::parse(&bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(format!("read resume metadata: {error}")),
        };
        Ok(stored
            .filter(|stored| stored.belongs_to(manifest_sha256))
            .unwrap_or_else(|| Self::new(manifest_sha256.to_string())))
    }

    pub(super) async fn save(&self, path: &Path) -> Result<(), String> {
        let payload = serde_json::to_vec(self)
            .map_err(|error| format!("serialize resume metadata: {error}"))?;
        let target = path.to_path_buf();
        tokio::task::spawn_blocking(move || write_file_atomically(&target, &payload))
            .await
            .map_err(|error| format!("resume metadata persistence task failed: {error}"))?
            .map_err(|error| format!("persist resume metadata: {error}"))
    }
}

fn with_suffix(output: &Path, suffix: &str, without_extension: &str) -> PathBuf {
    let extension = output.extension().and_then(|value| value.to_str());
    output.with_extension(format!(
        "{}.{suffix}",
        extension.unwrap_or(without_extension)
    ))
}

pub fn partial_path(output: &Path) -> PathBuf {
    with_suffix(output, "part", "download")
}

pub fn resume_sidecar_path(output: &Path) -> PathBuf {
    with_suffix(output, "resume.json", "part")
}

// The segments must be in number order
pub(super) fn manifest_sha256(segments: &[&UsenetTaskSegment]) -> String {
    let mut hasher = Sha256::new();
    for segment in segments {
        hasher.update(segment.number.to_be_bytes());
        hasher.update(segment.bytes.to_be_bytes());
        hasher.update(segment.message_id.as_bytes());
        hasher.update([0]);
    }
    hex::encode(hasher.finalize())
}

// The receipts whose bytes are still in the file
pub(super) fn intact_receipts(
    path: &Path,
    mut receipts: BTreeMap<u32, ResumeSegment>,
    length: u64,
) -> std::io::Result<BTreeMap<u32, ResumeSegment>> {
    let mut file = File::open(path)?;
    let mut buffer = vec![0u8; HASH_BUFFER_BYTES];
    let mut failed = None;
    receipts.retain(|_, receipt| {
        let end = receipt.offset.checked_add(receipt.length);
        if failed.is_some() || end.is_none_or(|end| end > length) {
            return false;
        }
        match hash_range(&mut file, &mut buffer, receipt) {
            Ok(hash) => hash == receipt.sha256,
            Err(error) => {
                failed = Some(error);
                false
            }
        }
    });
    match failed {
        Some(error) => Err(error),
        None => Ok(receipts),
    }
}

fn hash_range(
    file: &mut File,
    buffer: &mut [u8],
    receipt: &ResumeSegment,
) -> std::io::Result<String> {
    file.seek(SeekFrom::Start(receipt.offset))?;
    let mut hasher = Sha256::new();
    let mut remaining = receipt.length;
    while remaining > 0 {
        let wanted = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..wanted])?;
        hasher.update(&buffer[..wanted]);
        remaining -= wanted as u64;
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_resume_file_of_2_1_0_is_read_and_a_foreign_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin.resume.json");
        std::fs::write(
            &path,
            br#"{"version":2,"manifestSha256":"abc","completedSegments":[2],"segmentReceipts":{"2":{"offset":0,"length":9,"sha256":"x"}},"completedBytes":9,"expectedSize":20,"repaired":false}"#,
        )
        .unwrap();

        let stored = ResumeSidecar::load(&path, "abc").await.unwrap();
        assert_eq!(stored.segment_receipts[&2].length, 9);
        assert_eq!(stored.expected_size, Some(20));
        stored.save(&path).await.unwrap();
        assert_eq!(ResumeSidecar::load(&path, "abc").await.unwrap(), stored);

        let changed = ResumeSidecar::load(&path, "changed").await.unwrap();
        assert_eq!(changed, ResumeSidecar::new("changed".into()));
        std::fs::write(&path, b"{truncated").unwrap();
        let broken = ResumeSidecar::load(&path, "abc").await.unwrap();
        assert_eq!(broken, ResumeSidecar::new("abc".into()));
    }
}
