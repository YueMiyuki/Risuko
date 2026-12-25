use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use md5::{Digest, Md5};

use super::packets::Id;
use super::set::{RecoverySet, SourceFile};
use super::{limit, lock, memory_limit, parallel, worker_count, Par2Error, Watch};

const HASH_BUFFER_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Check {
    Intact,
    // The bad blocks, none when only the length is wrong
    Damaged(Vec<u32>),
}

type Key = (PathBuf, Id, u64);
type Record = (u64, SystemTime, Check);

#[derive(Default)]
pub struct VerifyMemo {
    records: Mutex<HashMap<Key, Record>>,
    pub(super) promoted: Mutex<Vec<PathBuf>>,
}

impl VerifyMemo {
    // Has the files of the sets that went well even when a later set failed
    pub fn take_promoted(&self) -> Vec<PathBuf> {
        std::mem::take(&mut *lock(&self.promoted))
    }
}

pub(super) fn check_set(
    set: &RecoverySet,
    incomplete: &BTreeSet<String>,
    memo: &VerifyMemo,
    watch: &Watch,
) -> Result<Vec<Check>, Par2Error> {
    let workers = workers(set.slice_size, set.files.len())?;
    parallel(set.files.iter().collect(), workers, |file: &SourceFile| {
        let is_incomplete = incomplete.contains(file.name());
        check_file(
            &file.input.source_path,
            file,
            set.slice_size,
            is_incomplete,
            memo,
            watch,
        )
    })
}

// Fewer threads rather than a refusal when the blocks are large
pub(super) fn workers(slice_size: u64, files: usize) -> Result<usize, Par2Error> {
    let per_worker = slice_size.saturating_add(HASH_BUFFER_BYTES as u64);
    let affordable = (memory_limit() / per_worker) as usize;
    if affordable == 0 {
        return Err(limit(
            "PAR2 verification would exceed the in-process memory limit",
        ));
    }
    Ok(worker_count(files).min(affordable))
}

pub(super) fn check_file(
    path: &Path,
    file: &SourceFile,
    slice_size: u64,
    is_incomplete: bool,
    memo: &VerifyMemo,
    watch: &Watch,
) -> Result<Check, Par2Error> {
    watch.check()?;
    let metadata = fs::metadata(path)?;
    let modified = metadata.modified().ok();
    let key = (path.to_path_buf(), file.md5, slice_size);
    if let Some((len, seen, check)) = lock(&memo.records).get(&key) {
        if *len == metadata.len() && Some(*seen) == modified {
            return Ok(check.clone());
        }
    }
    let check = match compare(path, file, slice_size, is_incomplete, metadata.len(), watch) {
        Ok(check) => check,
        // What cannot be read is rebuilt, and is looked at again next time
        Err(Par2Error::Io(error)) => {
            tracing::warn!(%error, path = %path.display(), "cannot read a file to verify");
            return Ok(Check::Damaged((0..file.slices.len() as u32).collect()));
        }
        Err(error) => return Err(error),
    };
    if let Some(modified) = modified {
        lock(&memo.records).insert(key, (metadata.len(), modified, check.clone()));
    }
    Ok(check)
}

fn compare(
    path: &Path,
    file: &SourceFile,
    slice_size: u64,
    is_incomplete: bool,
    len: u64,
    watch: &Watch,
) -> Result<Check, Par2Error> {
    let has_full_length = len == file.size;
    // A download with holes is known to differ, so its blocks are looked at first
    if is_incomplete || !has_full_length {
        let bad = bad_blocks(path, &file.slices, slice_size, watch)?;
        if !bad.is_empty() || !has_full_length {
            return Ok(Check::Damaged(bad));
        }
        return Ok(match md5_file(path, watch)? == file.md5 {
            true => Check::Intact,
            false => Check::Damaged(bad),
        });
    }
    if md5_file(path, watch)? == file.md5 {
        return Ok(Check::Intact);
    }
    Ok(Check::Damaged(bad_blocks(
        path,
        &file.slices,
        slice_size,
        watch,
    )?))
}

pub(super) fn md5_file(path: &Path, watch: &Watch) -> Result<Id, Par2Error> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Md5::new();
    let mut buffer = vec![0u8; HASH_BUFFER_BYTES];
    loop {
        watch.check()?;
        match file.read(&mut buffer)? {
            0 => return Ok(hasher.finalize().into()),
            read => hasher.update(&buffer[..read]),
        }
    }
}

// Fills the buffer, with zeros past the end of the file, and tells how much was read
pub(super) fn read_block(
    file: &mut impl Read,
    buffer: &mut [u8],
    watch: &Watch,
) -> Result<usize, Par2Error> {
    let mut filled = 0;
    while filled < buffer.len() {
        watch.check()?;
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
    buffer[filled..].fill(0);
    Ok(filled)
}

fn bad_blocks(
    path: &Path,
    slices: &[Id],
    slice_size: u64,
    watch: &Watch,
) -> Result<Vec<u32>, Par2Error> {
    let mut file = fs::File::open(path)?;
    let mut buffer = vec![0u8; slice_size as usize];
    let mut bad = Vec::new();
    for (index, expected) in (0u32..).zip(slices) {
        if read_block(&mut file, &mut buffer, watch)? == 0 {
            bad.extend(index..slices.len() as u32);
            break;
        }
        if Id::from(Md5::digest(&buffer)) != *expected {
            bad.push(index);
        }
    }
    Ok(bad)
}
