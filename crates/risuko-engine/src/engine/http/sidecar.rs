use std::fs;
use std::path::{Path, PathBuf};

use super::error::HttpError;
use super::plan::Plan;
use super::reply::is_strong_etag;
use super::{MAX_PIECE_SIZE, PIECE_SIZE};
use crate::engine::CHUNK_META_SUFFIX;

const VERSION: u32 = 2;

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct PieceProgress {
    pub i: u32,
    pub c: u32,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct ChunkMeta {
    pub version: u32,
    pub content_length: u64,
    pub piece_size: u32,
    pub etag: Option<String>,
    #[serde(default)]
    pub last_modified: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    pub pieces: Vec<PieceProgress>,
}

#[derive(Clone, Default)]
pub(super) struct Validators {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub origin: Option<String>,
}

impl Validators {
    pub(super) fn can_resume(&self) -> bool {
        self.etag.as_deref().is_some_and(is_strong_etag) || self.last_modified.is_some()
    }

    // Another server's validators say nothing about ours
    fn is_from_elsewhere(&self, origin: &Option<String>) -> bool {
        self.can_resume()
            && matches!((&self.origin, origin), (Some(saved), Some(now)) if saved != now)
    }

    fn matches(&self, current: &Validators) -> bool {
        let strong = |tag: &Option<String>| tag.clone().filter(|tag| is_strong_etag(tag));
        match (strong(&self.etag), strong(&current.etag)) {
            (Some(saved), Some(now)) => saved == now,
            (None, None) => {
                self.last_modified.is_some() && self.last_modified == current.last_modified
            }
            _ => false,
        }
    }
}

pub(super) fn path(part: &Path) -> PathBuf {
    let mut path = part.as_os_str().to_owned();
    path.push(CHUNK_META_SUFFIX);
    path.into()
}

fn parse(part: &Path) -> Option<ChunkMeta> {
    serde_json::from_slice(&fs::read(path(part)).ok()?).ok()
}

pub(super) fn delete(part: &Path) {
    let record = path(part);
    let _ = fs::remove_file(&record);
    let mut temporary = record.into_os_string();
    temporary.push(".tmp");
    let _ = fs::remove_file(temporary);
}

impl ChunkMeta {
    pub(super) fn capture(plan: &Plan, validators: &Validators) -> Self {
        let pieces = (0..plan.piece_count())
            .filter(|_| validators.can_resume())
            .map(|piece| PieceProgress {
                i: piece as u32,
                c: plan.written(piece),
            })
            .filter(|piece| piece.c > 0)
            .collect();
        Self {
            version: VERSION,
            content_length: plan.length,
            piece_size: plan.piece_size as u32,
            etag: validators.etag.clone(),
            last_modified: validators.last_modified.clone(),
            origin: validators.origin.clone(),
            pieces,
        }
    }

    pub(super) fn validators(&self) -> Validators {
        Validators {
            etag: self.etag.clone(),
            last_modified: self.last_modified.clone(),
            origin: self.origin.clone(),
        }
    }

    // A record without validators never replaces one that has them
    pub(super) fn write(&self, part: &Path) -> std::io::Result<()> {
        let record = path(part);
        if !self.validators().can_resume() && record.exists() {
            return Ok(());
        }
        let json = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        crate::traits::write_file_atomically(&record, &json).map_err(std::io::Error::other)
    }

    pub(super) fn load(part: &Path, length: u64, current: &Validators) -> Option<Self> {
        let mut meta = parse(part)?;
        let on_disk = fs::metadata(part).map(|file| file.len()).ok();
        let is_usable = meta.version == VERSION
            && meta.content_length == length
            && (PIECE_SIZE..=MAX_PIECE_SIZE).contains(&u64::from(meta.piece_size))
            && on_disk.is_some_and(|on_disk| on_disk <= length)
            && (meta.validators().matches(current)
                || meta.validators().is_from_elsewhere(&current.origin));
        if !is_usable {
            let _ = fs::remove_file(path(part));
            return None;
        }
        let on_disk = on_disk.unwrap_or(0);
        for piece in &mut meta.pieces {
            let offset = u64::from(piece.i) * u64::from(meta.piece_size);
            let kept = on_disk.saturating_sub(offset).min(u64::from(u32::MAX));
            piece.c = piece.c.min(kept as u32);
        }
        Some(meta)
    }

    pub(super) fn was_saved_by_another_server(&self, origin: &Option<String>) -> bool {
        self.validators().is_from_elsewhere(origin)
    }
}

pub(super) fn saved_file(part: &Path) -> Option<(u64, Validators)> {
    let meta = parse(part)?;
    let on_disk = fs::metadata(part).ok()?.len();
    let is_usable = meta.version == VERSION
        && meta.content_length > 0
        && on_disk <= meta.content_length
        && meta.validators().can_resume();
    is_usable.then(|| (meta.content_length, meta.validators()))
}

// The record goes first: a full-length part without one looks complete to a single connection
pub(super) fn preallocate(
    file: &fs::File,
    part: &Path,
    meta: &ChunkMeta,
    had_pieces: bool,
    allocate: impl FnOnce(&fs::File) -> std::io::Result<()>,
) -> Result<(), HttpError> {
    let failed =
        |e: std::io::Error| HttpError::Storage(format!("Failed to pre-allocate file: {e}"));
    if file.metadata().map_err(failed)?.len() > meta.content_length {
        file.set_len(meta.content_length).map_err(failed)?;
    }
    let before = file.metadata().map_err(failed)?.len();
    let had_record = path(part).exists();
    if let Err(e) = meta.write(part) {
        if !had_record {
            // Only a part written by one connection may stay, any other could have holes
            if had_pieces || before >= meta.content_length {
                let _ = file.set_len(0);
            }
            return Err(HttpError::NoRecord(e.to_string()));
        }
    }
    allocate(file)
        .inspect_err(|_| {
            if !had_record && file.set_len(before).is_ok() {
                delete(part);
            }
        })
        .map_err(failed)
}

#[cfg(test)]
mod tests;
