use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio_util::sync::CancellationToken;

use crate::md4::Md4;
use crate::types::{part_hash_count, ED2K_CHUNK_SIZE};

pub(crate) fn hash_range(
    file: &std::fs::File,
    start: u64,
    end: u64,
    cancel: &CancellationToken,
) -> io::Result<[u8; 16]> {
    let mut buf = vec![0u8; 256 * 1024];
    let mut hasher = Md4::new();
    let mut offset = start;
    while offset < end {
        if cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let want = (end - offset).min(buf.len() as u64) as usize;
        risuko_util::pread_exact(file, offset, &mut buf[..want])?;
        hasher.update(&buf[..want]);
        offset += want as u64;
    }
    Ok(hasher.finalize())
}

// extra hashing threads of the whole process, so that many files at once do not multiply them
static HELPERS: AtomicUsize = AtomicUsize::new(0);
const MAX_HELPERS: usize = 7;

struct Helpers(usize);

impl Helpers {
    fn take(wanted: usize) -> Self {
        let free = |used| MAX_HELPERS.saturating_sub(used).min(wanted);
        let order = Ordering::Relaxed;
        let used = HELPERS
            .try_update(order, order, |used| Some(used + free(used)))
            .unwrap_or_else(|used| used);
        Self(free(used))
    }
}

impl Drop for Helpers {
    fn drop(&mut self) {
        HELPERS.fetch_sub(self.0, Ordering::Relaxed);
    }
}

// hashes the ranges, several at once, results in the order of `ranges`
pub(crate) fn hash_ranges(
    file: &std::fs::File,
    ranges: &[(u64, u64)],
    cancel: &CancellationToken,
) -> Vec<io::Result<[u8; 16]>> {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let helpers = Helpers::take(cores.min(ranges.len()).saturating_sub(1));
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(&(start, end)) = ranges.get(index) else {
                return done;
            };
            done.push((index, hash_range(file, start, end, cancel)));
        }
    };
    let mut done: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..helpers.0).map(|_| scope.spawn(work)).collect();
        let mut done = work();
        for handle in handles {
            done.extend(
                handle
                    .join()
                    .unwrap_or_else(|e| std::panic::resume_unwind(e)),
            );
        }
        done
    });
    done.sort_unstable_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, hash)| hash).collect()
}

fn root_of(hashset: &[[u8; 16]]) -> [u8; 16] {
    let mut root = Md4::new();
    root.update(hashset.as_flattened());
    root.finalize()
}

pub(crate) fn hashset_matches(file_hash: &[u8; 16], size: u64, hashset: &[[u8; 16]]) -> bool {
    if size < ED2K_CHUNK_SIZE {
        return hashset.is_empty();
    }
    hashset.len() as u64 == part_hash_count(size) && root_of(hashset) == *file_hash
}

// the file hash and, for files of a part or more, the hash of every part
pub fn hash_file(path: &Path, cancel: &CancellationToken) -> io::Result<([u8; 16], Vec<[u8; 16]>)> {
    let file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let ranges: Vec<(u64, u64)> = (0..part_hash_count(size))
        .map(|i| (i * ED2K_CHUNK_SIZE, size.min((i + 1) * ED2K_CHUNK_SIZE)))
        .collect();
    let mut hashes = hash_ranges(&file, &ranges, cancel)
        .into_iter()
        .collect::<io::Result<Vec<_>>>()?;
    if size < ED2K_CHUNK_SIZE {
        return Ok((hashes.remove(0), Vec::new()));
    }
    Ok((root_of(&hashes), hashes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_file_follows_the_emule_part_convention() {
        let dir = tempfile::tempdir().unwrap();
        let md4 = |data: &[u8]| {
            let mut hasher = Md4::new();
            hasher.update(data);
            hasher.finalize()
        };
        let chunk = ED2K_CHUNK_SIZE as usize;
        for (len, parts) in [(100, 0), (chunk, 2), (chunk * 2 + 7, 3)] {
            let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let path = dir.path().join(len.to_string());
            std::fs::write(&path, &data).unwrap();
            let (hash, hashset) = hash_file(&path, &CancellationToken::new()).unwrap();
            assert_eq!(hashset.len(), parts);
            if parts == 0 {
                assert_eq!(hash, md4(&data));
                continue;
            }
            let expected: Vec<_> = (0..parts)
                .map(|i| md4(&data[(i * chunk).min(len)..((i + 1) * chunk).min(len)]))
                .collect();
            assert_eq!(hashset, expected);
            assert_eq!(hash, md4(expected.as_flattened()));
            assert!(hashset_matches(&hash, len as u64, &hashset));
        }
    }

    #[test]
    fn a_short_file_fails_the_range_instead_of_hashing_less() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, b"abc").unwrap();
        let file = std::fs::File::open(&path).unwrap();
        assert!(hash_range(&file, 0, 4, &CancellationToken::new()).is_err());
    }
}
