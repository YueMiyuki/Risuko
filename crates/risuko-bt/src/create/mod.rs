mod collect;
mod encode;
mod hash;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use super::core::hash::{Id20, Id32};
use super::core::metainfo::{parse_torrent, MetaVersion, MAX_PIECES};
use super::core::peer_id::CLIENT_VERSION;
use collect::{collect_files, SourceFile};

pub const MIN_PIECE_LENGTH: u32 = 16 * 1024;
pub const MAX_PIECE_LENGTH: u32 = 64 * 1024 * 1024;
const AUTO_MAX_PIECE_LENGTH: u32 = 16 * 1024 * 1024;
const TARGET_PIECES: u64 = 1500;

#[derive(Debug, thiserror::Error)]
pub enum CreateError {
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{} has a name that is not valid UTF-8 or not allowed in a torrent", .0.display())]
    BadName(PathBuf),
    #[error("there are no files to add")]
    Empty,
    #[error("piece length must be a power of two between 16 KiB and 64 MiB")]
    BadPieceLength,
    #[error("{pieces} pieces would be needed, more than the {limit} a torrent may have; choose a larger piece size")]
    TooManyPieces { pieces: u64, limit: u64 },
    #[error("{files} files each need a piece of their own in a v2 or hybrid torrent, more than the {limit} pieces a torrent may have; add fewer files or create a v1 torrent")]
    TooManyFiles { files: u64, limit: u64 },
    #[error("{} changed while it was being hashed", .0.display())]
    Changed(PathBuf),
    #[error("cancelled")]
    Cancelled,
    #[error("created torrent did not parse back: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone)]
pub struct CreateOptions {
    pub version: MetaVersion,
    pub piece_length: Option<u32>,
    pub trackers: Vec<Vec<String>>,
    pub web_seeds: Vec<String>,
    pub comment: Option<String>,
    pub source: Option<String>,
    pub private: bool,
    pub created_by: Option<String>,
    pub creation_date: Option<i64>,
    pub exclude: Vec<PathBuf>,
}

impl Default for CreateOptions {
    fn default() -> Self {
        Self {
            version: MetaVersion::Hybrid,
            piece_length: None,
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            comment: None,
            source: None,
            private: false,
            created_by: Some(CLIENT_VERSION.to_string()),
            creation_date: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .and_then(|d| i64::try_from(d.as_secs()).ok()),
            exclude: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CreatedTorrent {
    pub bytes: Vec<u8>,
    pub seed_dir: PathBuf,
    pub name: String,
    pub info_hash_v1: Option<Id20>,
    pub info_hash_v2: Option<Id32>,
    pub piece_length: u32,
    pub total_length: u64,
    pub file_count: usize,
    pub magnet: String,
    pub stamps: Vec<FileStamp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStamp {
    pub path: Vec<String>,
    pub length: u64,
    pub modified: SystemTime,
}

pub fn auto_piece_length(total_length: u64) -> u32 {
    let target = total_length / TARGET_PIECES;
    let mut length = MIN_PIECE_LENGTH;
    while (length as u64) < target && length < AUTO_MAX_PIECE_LENGTH {
        length *= 2;
    }
    length
}

fn check_piece_count(
    version: MetaVersion,
    piece_length: u32,
    file_lengths: impl Iterator<Item = u64>,
) -> Result<(), CreateError> {
    let piece = piece_length as u64;
    let (total, aligned, files) =
        file_lengths.fold((0u64, 0u64, 0u64), |(total, aligned, files), length| {
            (
                total.saturating_add(length),
                aligned.saturating_add(length.div_ceil(piece)),
                files + u64::from(length > 0),
            )
        });
    if version.has_v2() && files > MAX_PIECES {
        return Err(CreateError::TooManyFiles {
            files,
            limit: MAX_PIECES,
        });
    }
    let by_total = total.div_ceil(piece);
    let pieces = match version {
        MetaVersion::V1 => by_total,
        MetaVersion::V2 => aligned,
        MetaVersion::Hybrid => by_total.max(aligned),
    };
    if pieces > MAX_PIECES {
        return Err(CreateError::TooManyPieces {
            pieces,
            limit: MAX_PIECES,
        });
    }
    Ok(())
}

pub fn throttled(interval: Duration, mut report: impl FnMut(u64, u64)) -> impl FnMut(u64, u64) {
    let mut last: Option<Instant> = None;
    move |done, total| {
        if done == total || last.is_none_or(|t| t.elapsed() >= interval) {
            last = Some(Instant::now());
            report(done, total);
        }
    }
}

pub struct Plan {
    root: PathBuf,
    name: String,
    files: Vec<SourceFile>,
    single: bool,
    pub piece_length: u32,
    pub total_length: u64,
}

pub fn plan(root: &Path, opts: &CreateOptions) -> Result<Plan, CreateError> {
    let (mut root, name, files, mut single) = collect_files(root, &opts.exclude)?;
    if opts.version == MetaVersion::V2
        && !single
        && matches!(files.as_slice(), [only] if only.components == [name.as_str()])
    {
        root = files[0].path.clone();
        single = true;
    }
    let total_length: u64 = files.iter().map(|f| f.length).sum();
    if total_length == 0 {
        return Err(CreateError::Empty);
    }
    let piece_length = match opts.piece_length {
        Some(len)
            if len.is_power_of_two() && (MIN_PIECE_LENGTH..=MAX_PIECE_LENGTH).contains(&len) =>
        {
            len
        }
        Some(_) => return Err(CreateError::BadPieceLength),
        None => auto_piece_length(total_length),
    };
    Ok(Plan {
        root,
        name,
        files,
        single,
        piece_length,
        total_length,
    })
}

pub fn create_torrent(
    root: &Path,
    opts: &CreateOptions,
    progress: impl FnMut(u64, u64),
    cancel: &AtomicBool,
) -> Result<CreatedTorrent, CreateError> {
    plan(root, opts)?.create(opts, progress, cancel)
}

fn padding_after(length: u64, piece_length: u32) -> u64 {
    let piece = piece_length as u64;
    (piece - length % piece) % piece
}

impl Plan {
    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    pub fn hybrid_padding(&self) -> u64 {
        self.hybrid_padding_with(self.piece_length)
    }

    pub fn hybrid_padding_with(&self, piece_length: u32) -> u64 {
        self.files.split_last().map_or(0, |(_, rest)| {
            rest.iter()
                .map(|f| padding_after(f.length, piece_length))
                .sum()
        })
    }

    pub fn create(
        self,
        opts: &CreateOptions,
        progress: impl FnMut(u64, u64),
        cancel: &AtomicBool,
    ) -> Result<CreatedTorrent, CreateError> {
        self.create_on(hash::hash_threads(), opts, progress, cancel)
    }

    fn create_on(
        self,
        threads: usize,
        opts: &CreateOptions,
        progress: impl FnMut(u64, u64),
        cancel: &AtomicBool,
    ) -> Result<CreatedTorrent, CreateError> {
        check_piece_count(
            opts.version,
            self.piece_length,
            self.files.iter().map(|f| f.length),
        )?;
        let hashed = hash::hash_files(&self, opts.version, threads, progress, cancel)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(CreateError::Cancelled);
        }
        let stamps = self
            .files
            .iter()
            .zip(&hashed.files)
            .filter_map(|(file, hashes)| {
                Some(FileStamp {
                    path: self.torrent_path(file),
                    length: file.length,
                    modified: hashes.modified?,
                })
            })
            .collect();
        let encoded = encode::torrent(&self, opts, hashed);
        parse_torrent(&encoded.bytes).map_err(|e| CreateError::Invalid(e.to_string()))?;
        Ok(CreatedTorrent {
            bytes: encoded.bytes,
            info_hash_v1: encoded.info_hash_v1,
            info_hash_v2: encoded.info_hash_v2,
            magnet: encoded.magnet,
            piece_length: self.piece_length,
            total_length: self.total_length,
            file_count: self.files.len(),
            seed_dir: self.root.parent().unwrap_or(&self.root).to_path_buf(),
            name: self.name,
            stamps,
        })
    }

    // A single file goes by the torrent's name, the files of a folder by their place in it
    fn torrent_path(&self, file: &SourceFile) -> Vec<String> {
        match self.single {
            true => vec![self.name.clone()],
            false => file.components.clone(),
        }
    }
}
