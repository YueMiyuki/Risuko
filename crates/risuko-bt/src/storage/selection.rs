use std::collections::HashSet;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use risuko_util::{pread_exact, pwrite_all};
use tokio::task;

use super::io_path::drop_files;
use super::{blocking, FilesystemStorage, StorageError, KEPT_FILES_CHANGED};

const COPY_CHUNK: u64 = 1024 * 1024;

// The parts of a file that share a piece with a neighbour, all that a part file can hold
fn boundary_ranges(offset: u64, length: u64, piece_length: u64) -> Vec<(u64, u64)> {
    if length == 0 || piece_length == 0 {
        return Vec::new();
    }
    let first_end = (piece_length - offset % piece_length).min(length);
    let last_start = ((offset + length - 1) / piece_length * piece_length).saturating_sub(offset);
    if last_start <= first_end {
        vec![(0, length)]
    } else {
        vec![(0, first_end), (last_start, length - last_start)]
    }
}

fn open_part_file(path: &Path) -> io::Result<Option<File>> {
    match File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn copy_ranges(from: &File, to: &File, ranges: &[(u64, u64)]) -> io::Result<()> {
    let from_len = from.metadata()?.len();
    let mut buf = vec![0u8; COPY_CHUNK as usize];
    for &(start, len) in ranges {
        let end = (start + len).min(from_len);
        let mut at = start;
        while at < end {
            let chunk = &mut buf[..(end - at).min(COPY_CHUNK) as usize];
            pread_exact(from, at, chunk)?;
            pwrite_all(to, at, chunk)?;
            at += chunk.len() as u64;
        }
    }
    Ok(())
}

impl FilesystemStorage {
    // Sends unselected files to part files, returns the selected ones that have to move back
    pub async fn set_selection(&self, selected: Option<&HashSet<usize>>) -> Vec<usize> {
        let Some(parts_dir) = self.parts_dir.clone() else {
            return Vec::new();
        };
        // Exclusive so no in-flight write lands in a real file being rerouted
        let _exclusive = self.io_gate.write().await;
        self.invalidate_read_cache();
        let is_first = !self.has_selection.swap(true, Ordering::Relaxed);
        let candidates: Vec<(usize, PathBuf, bool, bool)> = self
            .layout
            .files()
            .iter()
            .enumerate()
            .filter(|(idx, f)| !f.padding && f.length > 0 && !self.is_shadowed(*idx))
            .map(|(idx, f)| {
                let is_unselected = selected.is_some_and(|set| !set.contains(&idx));
                (
                    idx,
                    f.path.clone(),
                    is_unselected,
                    self.can_open_existing(idx),
                )
            })
            .collect();
        let newly_shadowed = task::spawn_blocking(move || {
            let needs_part = |(idx, path, is_unselected, is_ours): (usize, PathBuf, bool, bool)| {
                let has_part = || parts_dir.join(idx.to_string()).exists();
                let needs = if is_ours && path.exists() {
                    // Our data is in the part file, so this one belongs to someone else
                    is_first && is_unselected && has_part()
                } else {
                    is_unselected || has_part()
                };
                needs.then_some(idx)
            };
            candidates.into_iter().filter_map(needs_part).collect()
        })
        .await
        .unwrap_or_else(|_| Vec::new());
        let mut shadowed = self.shadowed.lock();
        for idx in newly_shadowed {
            shadowed[idx] = true;
        }
        (0..shadowed.len())
            .filter(|idx| shadowed[*idx] && selected.is_none_or(|set| set.contains(idx)))
            .collect()
    }

    pub async fn promote_file(&self, idx: usize) -> Result<(), StorageError> {
        let _exclusive = self.io_gate.write().await;
        self.invalidate_read_cache();
        let Some(part_path) = self.part_path(idx).filter(|_| self.is_shadowed(idx)) else {
            return Ok(());
        };
        if self.keep_files {
            return self.return_to_kept_file(idx, part_path).await;
        }
        let file = &self.layout.files()[idx];
        let ranges = boundary_ranges(file.offset, file.length, self.piece_length);
        // Closed before the move, on Windows that can still change the date of the part file
        if let Some(open) = self.pool.take(self.key(idx, true)) {
            self.owner.unsynced.lock().insert(part_path.clone());
            drop_files(vec![open]).await;
        }
        let copy_from = part_path.clone();
        let watch = self.watch.clone();
        let part = blocking(move || {
            let part = open_part_file(&copy_from)?;
            watch.moves_from(idx, part.as_ref());
            Ok(part)
        })
        .await?;
        // The part file stays in use, but nothing is known about it anymore
        let real = self
            .real_handle(idx, true)
            .await
            .inspect_err(|_| self.watch.distrust(idx))?;
        self.owner.is_dirty.store(true, Ordering::Relaxed);
        #[cfg(test)]
        self.hooks.pause_at_write_hold().await;
        #[cfg(test)]
        let fails = self.hooks.takes_promote_failure();
        let after = self.after_write(vec![(
            self.key(idx, false),
            file.path.clone(),
            real.clone(),
        )]);
        let copied = blocking(move || {
            let copied = match part {
                #[cfg(test)]
                Some(_) if fails => Err(io::ErrorKind::StorageFull.into()),
                Some(part) => real.write(|real| copy_ranges(&part, real, &ranges)),
                None => Ok(()),
            };
            after.run();
            copied
        })
        .await;
        if let Err(error) = copied {
            self.watch.distrust(idx);
            return Err(error.into());
        }
        self.shadowed.lock()[idx] = false;
        self.remove_part_file(part_path).await;
        Ok(())
    }

    async fn return_to_kept_file(
        &self,
        idx: usize,
        part_path: PathBuf,
    ) -> Result<(), StorageError> {
        let path = self.layout.files()[idx].path.clone();
        let is_back = task::spawn_blocking(move || path.exists()).await;
        if !is_back.unwrap_or(false) {
            return Err(StorageError::Io(io::Error::other(KEPT_FILES_CHANGED)));
        }
        if let Some(open) = self.pool.take(self.key(idx, true)) {
            drop_files(vec![open]).await;
        }
        self.watch.distrust(idx);
        self.shadowed.lock()[idx] = false;
        self.remove_part_file(part_path).await;
        Ok(())
    }

    async fn remove_part_file(&self, part_path: PathBuf) {
        let parts_dir = self.parts_dir.clone();
        let _ = task::spawn_blocking(move || {
            let _ = std::fs::remove_file(&part_path);
            if let Some(dir) = parts_dir {
                if std::fs::remove_dir(&dir).is_ok() {
                    if let Some(parent) = dir.parent() {
                        let _ = std::fs::remove_dir(parent);
                    }
                }
            }
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boundary_ranges_cover_first_and_last_piece() {
        assert_eq!(boundary_ranges(10, 50, 16), vec![(0, 6), (38, 12)]);
        assert_eq!(boundary_ranges(3, 5, 16), vec![(0, 5)]);
        assert_eq!(boundary_ranges(10, 20, 16), vec![(0, 20)]);
        assert!(boundary_ranges(0, 0, 16).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_part_file_that_cannot_be_opened_is_an_error_and_a_missing_one_is_not() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("0");
        assert!(open_part_file(&path).unwrap().is_none());
        std::os::unix::fs::symlink("0", &path).unwrap();
        assert!(open_part_file(&path).is_err());
    }
}
