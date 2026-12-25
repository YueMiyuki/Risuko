use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use super::set::SourceFile;
use super::{ensure_regular_file, limit, Par2Error, Watch};
use crate::engine::http::sync_directory;

const STAGE_PREFIX: &str = ".risuko-par2-";
const COPY_BUFFER_BYTES: usize = 256 * 1024;
const ZERO_CHUNK_BYTES: usize = 128 * 1024;

// A hidden folder beside the outputs where files are prepared, gone when dropped
pub(super) struct Stage {
    dir: PathBuf,
    can_link: bool,
}

impl Stage {
    pub(super) fn create(destination: &Path) -> Result<Self, Par2Error> {
        remove_abandoned(destination);
        let dir = destination.join(format!("{STAGE_PREFIX}{}-{}", std::process::id(), unique()));
        fs::create_dir(&dir)?;
        let (probe, link) = (dir.join(".probe"), dir.join(".probe-link"));
        let can_link = fs::File::create(&probe)
            .and_then(|_| fs::hard_link(&probe, &link))
            .is_ok();
        // A download may carry either name
        let _ = fs::remove_file(probe);
        let _ = fs::remove_file(link);
        Ok(Self { dir, can_link })
    }

    pub(super) fn path(&self, file: &SourceFile) -> PathBuf {
        self.dir.join(file.name())
    }

    pub(super) fn ensure_space(
        &self,
        copied: u64,
        linked: u64,
        reserve: u64,
    ) -> Result<(), Par2Error> {
        let linked = if self.can_link { 0 } else { linked };
        let required = copied.saturating_add(linked).saturating_add(reserve);
        if risuko_util::available_space(&self.dir)? < required {
            return Err(limit(
                "insufficient free space for PAR2 staging and reserve",
            ));
        }
        Ok(())
    }

    // Tells whether it had to copy
    pub(super) fn link_or_copy(
        &self,
        source: &Path,
        destination: &Path,
        watch: &Watch,
    ) -> Result<bool, Par2Error> {
        watch.check()?;
        ensure_regular_file(source)?;
        if fs::hard_link(source, destination).is_ok() {
            return Ok(false);
        }
        sparse_copy(source, destination, watch)?;
        Ok(true)
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn unique() -> String {
    risuko_util::format_uuid_v4_simple(rand::random())
}

// A process that was killed mid-repair leaves its folder behind
fn remove_abandoned(destination: &Path) {
    let Ok(entries) = fs::read_dir(destination) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let owner = name
            .to_str()
            .and_then(|name| name.strip_prefix(STAGE_PREFIX))
            .and_then(|rest| rest.split_once('-'))
            .and_then(|(pid, _)| pid.parse::<u32>().ok());
        let is_abandoned = owner.is_some_and(|pid| {
            pid != std::process::id() && !crate::traits::process_may_be_running(pid)
        });
        if is_abandoned && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            if let Err(error) = fs::remove_dir_all(entry.path()) {
                tracing::warn!(%error, "cannot remove an old PAR2 staging folder");
            }
        }
    }
}

// Holes stay holes, so a mostly missing file takes no room
pub(super) fn sparse_copy(
    source: &Path,
    destination: &Path,
    watch: &Watch,
) -> Result<(), Par2Error> {
    ensure_regular_file(source)?;
    let mut reader = fs::File::open(source)?;
    let mut writer = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(destination)?;
    let mut buffer = vec![0u8; COPY_BUFFER_BYTES];
    let mut length = 0u64;
    loop {
        watch.check()?;
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        for chunk in buffer[..read].chunks(ZERO_CHUNK_BYTES) {
            let is_zero = chunk.first() == Some(&0) && chunk[1..] == chunk[..chunk.len() - 1];
            if !is_zero {
                writer.seek(SeekFrom::Start(length))?;
                writer.write_all(chunk)?;
            }
            length += chunk.len() as u64;
        }
    }
    writer.set_len(length)?;
    Ok(())
}

pub(super) fn set_len(path: &Path, len: u64) -> io::Result<()> {
    fs::OpenOptions::new().write(true).open(path)?.set_len(len)
}

struct Promotion {
    source: PathBuf,
    destination: PathBuf,
    backup: Option<PathBuf>,
}

// Moves the staged files to their final paths, all of them or none
pub(super) fn promote(
    stage: &Stage,
    files: &[&SourceFile],
    watch: &Watch,
) -> Result<Vec<PathBuf>, Par2Error> {
    let mut promotions = Vec::new();
    let result = files.iter().try_for_each(|file| {
        watch.check()?;
        let staged = stage.path(file);
        let output = &file.input.output_path;
        if output.exists() && *output != file.input.source_path {
            return Err(Par2Error::Repair(format!(
                "repair output {} appeared while the task was running",
                output.display()
            )));
        }
        ensure_regular_file(&staged)?;
        risuko_util::sync_all(&fs::OpenOptions::new().write(true).open(&staged)?)?;
        promotions.push(promote_one(&staged, output)?);
        Ok(())
    });
    if let Err(error) = result.and_then(|()| watch.check()) {
        roll_back(promotions);
        return Err(error);
    }
    remove_backups(&promotions, sync_directory);
    Ok(promotions
        .into_iter()
        .map(|done| done.destination)
        .collect())
}

fn promote_one(source: &Path, destination: &Path) -> Result<Promotion, Par2Error> {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let backup = destination.exists().then(|| {
        let name = destination
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        // The whole name must still fit what a file system takes
        let name = risuko_util::truncate_filename(&name, 150);
        destination.with_file_name(format!(".{name}.risuko-par2-backup-{}", unique()))
    });
    if let Some(backup) = &backup {
        fs::rename(destination, backup)?;
    }
    if let Err(error) = fs::rename(source, destination) {
        if let Some(backup) = &backup {
            let _ = fs::rename(backup, destination);
        }
        return Err(error.into());
    }
    Ok(Promotion {
        source: source.to_path_buf(),
        destination: destination.to_path_buf(),
        backup,
    })
}

fn roll_back(promotions: Vec<Promotion>) {
    for done in promotions.into_iter().rev() {
        let _ = fs::rename(&done.destination, &done.source);
        if let Some(backup) = done.backup {
            let _ = fs::rename(backup, done.destination);
        }
    }
}

fn remove_backups(promotions: &[Promotion], sync: impl Fn(&Path) -> Result<(), String>) {
    let replaced = || promotions.iter().filter(|done| done.backup.is_some());
    let folders: BTreeSet<&Path> = replaced()
        .filter_map(|done| done.destination.parent())
        .collect();
    // The backup is the only other copy, so a power cut must not undo the renames once it is gone
    for folder in folders {
        if let Err(error) = sync(folder) {
            tracing::debug!("[usenet] {error}");
        }
    }
    for backup in replaced().filter_map(|done| done.backup.as_ref()) {
        let _ = fs::remove_file(backup);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::usenet::par2::Par2InputFile;

    fn watch() -> Watch<'static> {
        Watch {
            cancel: None,
            started: std::time::Instant::now(),
            elapsed_before: Default::default(),
            max_seconds: 60,
        }
    }

    #[test]
    fn a_replaced_file_is_flushed_before_its_backup_goes() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("staged"), b"new").unwrap();
        fs::write(dir.path().join("a.bin"), b"old").unwrap();
        let done = promote_one(&dir.path().join("staged"), &dir.path().join("a.bin")).unwrap();
        let backup = done.backup.clone().unwrap();
        let synced = std::cell::Cell::new(false);

        remove_backups(&[done], |folder| {
            assert_eq!(folder, dir.path());
            assert!(backup.exists());
            synced.set(true);
            Ok(())
        });

        assert!(synced.get());
        assert!(!backup.exists());
        assert_eq!(fs::read(dir.path().join("a.bin")).unwrap(), b"new");
    }

    #[test]
    fn a_failed_promotion_puts_the_earlier_files_back() {
        let dir = tempfile::tempdir().unwrap();
        let stage = Stage::create(dir.path()).unwrap();
        let inputs = ["a.bin", "b.bin"].map(|name| Par2InputFile {
            manifest_name: name.into(),
            source_path: dir.path().join(name),
            output_path: dir.path().join(name),
            expected_size: None,
            listed_bytes: 3,
        });
        let files = inputs.each_ref().map(|input| SourceFile {
            input,
            size: 3,
            md5: [0; 16],
            slices: Vec::new(),
        });
        fs::write(dir.path().join("a.bin"), b"old").unwrap();
        fs::write(stage.path(&files[0]), b"new").unwrap();

        // b.bin was never staged
        assert!(promote(&stage, &[&files[0], &files[1]], &watch()).is_err());

        assert_eq!(fs::read(dir.path().join("a.bin")).unwrap(), b"old");
        assert_eq!(fs::read(stage.path(&files[0])).unwrap(), b"new");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_copy_keeps_zero_runs_and_the_length() {
        let dir = tempfile::tempdir().unwrap();
        let data = [
            vec![0u8; ZERO_CHUNK_BYTES],
            vec![0xAB; ZERO_CHUNK_BYTES],
            vec![0u8; ZERO_CHUNK_BYTES * 2 + 17],
        ]
        .concat();
        let (source, copy) = (dir.path().join("source"), dir.path().join("copy"));
        fs::write(&source, &data).unwrap();

        sparse_copy(&source, &copy, &watch()).unwrap();

        assert_eq!(fs::read(&copy).unwrap(), data);
    }

    #[test]
    fn only_folders_of_processes_that_are_gone_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let abandoned = dir.path().join(format!("{STAGE_PREFIX}999999999-aa"));
        let own = dir
            .path()
            .join(format!("{STAGE_PREFIX}{}-bb", std::process::id()));
        fs::create_dir(&abandoned).unwrap();
        fs::create_dir(&own).unwrap();

        let stage = Stage::create(dir.path()).unwrap();

        assert!(!abandoned.exists());
        assert!(own.exists() && stage.dir.exists());
        drop(stage);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
