use std::fs::Metadata;
use std::io;
use std::path::PathBuf;
use std::time::{Instant, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use tokio::task;

use super::open::{plain_file, PlainDirs};
use super::FilesystemStorage;

const ABSENT_STAMP: [u8; 24] = [0xff; 24];

// Length and date of one file, the record on disk is a hash over these
fn disk_stamp(file: Option<&Metadata>) -> io::Result<[u8; 24]> {
    let Some(meta) = file else {
        return Ok(ABSENT_STAMP);
    };
    let modified = meta.modified()?.duration_since(UNIX_EPOCH);
    let modified = modified.map_err(io::Error::other)?.as_nanos();
    let mut stamp = [0; 24];
    stamp[..8].copy_from_slice(&meta.len().to_le_bytes());
    stamp[8..].copy_from_slice(&modified.to_le_bytes());
    Ok(stamp)
}

fn has_payload(meta: &Metadata) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::MetadataExt::blocks(meta) > 0
    }
    #[cfg(not(unix))]
    {
        meta.len() > 0
    }
}

struct Surveyed {
    idx: usize,
    path: PathBuf,
    part: Option<PathBuf>,
    is_shadowed: bool,
    is_ours: bool,
}

impl FilesystemStorage {
    pub async fn has_existing_payload_files(&self) -> bool {
        let paths: Vec<PathBuf> = self
            .layout
            .files()
            .iter()
            .enumerate()
            .filter(|(idx, f)| f.length > 0 && !f.padding && self.can_open_existing(*idx))
            .map(|(_, f)| f.path.clone())
            .collect();
        let parts_dir = self.parts_dir.clone();
        task::spawn_blocking(move || {
            let has_parts = parts_dir
                .and_then(|dir| std::fs::read_dir(dir).ok())
                .is_some_and(|mut entries| entries.next().is_some());
            has_parts
                || paths
                    .iter()
                    .any(|p| std::fs::metadata(p).is_ok_and(|m| has_payload(&m)))
        })
        .await
        .unwrap_or(false)
    }

    pub(crate) fn watch_files(&self) {
        self.watch.restart(self.layout.files().len());
    }

    pub(crate) fn stop_watching(&self) {
        self.watch.restart(0);
    }

    pub(crate) fn distrust(&self, offset: u64, len: u64) {
        for span in self.layout.spans_for(offset, len) {
            if !self.layout.files()[span.file_index].padding {
                self.watch.distrust(span.file_index);
            }
        }
    }

    pub(crate) async fn disk_state(&self) -> Option<[u8; 32]> {
        let watch = self.watch.clone();
        let note = move |idx, file: Option<&Metadata>| {
            if let Some(meta) = file {
                watch.found(idx, meta);
            }
            false
        };
        self.survey(None, note).await.map(|(state, _)| state)
    }

    // Also names the files that may not hold what was written, `needed` is how far each has to reach
    pub(crate) async fn settled_disk_state(
        &self,
        needed: Vec<u64>,
        deadline: Instant,
    ) -> Option<([u8; 32], Vec<usize>)> {
        if !self.watch.is_active() {
            return None;
        }
        let watch = self.watch.clone();
        let lengths: Vec<u64> = self.layout.files().iter().map(|file| file.length).collect();
        let is_doubtful = move |idx: usize, file: Option<&Metadata>| {
            let holds_all = |meta: &Metadata| {
                (needed[idx]..=lengths[idx]).contains(&meta.len()) && watch.is_unchanged(idx, meta)
            };
            needed[idx] > 0 && !file.is_some_and(holds_all)
        };
        self.survey(Some(deadline), is_doubtful).await
    }

    // Hashes the stamps of every file and part file, and collects the files `picks` chooses
    async fn survey(
        &self,
        deadline: Option<Instant>,
        picks: impl Fn(usize, Option<&Metadata>) -> bool + Send + 'static,
    ) -> Option<([u8; 32], Vec<usize>)> {
        let root = self.layout.root().to_path_buf();
        let parts_dir = self.parts_dir.clone();
        let files: Vec<Surveyed> = self
            .layout
            .files()
            .iter()
            .enumerate()
            .filter(|(_, file)| !file.padding && file.length > 0)
            .map(|(idx, file)| Surveyed {
                idx,
                path: file.path.clone(),
                part: self.part_path(idx),
                is_shadowed: self.is_shadowed(idx),
                is_ours: self.can_open_existing(idx),
            })
            .collect();
        let survey = move || -> io::Result<([u8; 32], Vec<usize>)> {
            let has_parts = parts_dir.is_some_and(|dir| dir.exists());
            let mut dirs = PlainDirs::default();
            let mut state = Sha256::new();
            let mut picked = Vec::new();
            for surveyed in files {
                if deadline.is_some_and(|at| Instant::now() >= at) {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                let file = match surveyed.is_ours {
                    true => plain_file(&surveyed.path, &root, &mut dirs)?,
                    false => None,
                };
                let part = match surveyed.part.filter(|_| has_parts) {
                    Some(part) => plain_file(&part, &root, &mut dirs)?,
                    None => None,
                };
                state.update(disk_stamp(file.as_ref())?);
                state.update(disk_stamp(part.as_ref())?);
                // With both there, the next start may read the other one
                let in_use = match (file, part) {
                    (Some(file), None) if !surveyed.is_shadowed => Some(file),
                    (None, Some(part)) if surveyed.is_shadowed => Some(part),
                    _ => None,
                };
                if picks(surveyed.idx, in_use.as_ref()) {
                    picked.push(surveyed.idx);
                }
            }
            Ok((state.finalize().into(), picked))
        };
        task::spawn_blocking(survey).await.ok()?.ok()
    }
}
