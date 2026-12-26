use std::collections::HashSet;
use std::fs::{self, File, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use risuko_util::sync::Mutex;
use sha2::{Digest, Sha256};

use super::sidecar::{partial_path, resume_sidecar_path, ResumeSidecar};

const LOCK_DIR: &str = ".risuko-usenet-locks";

// The names the running tasks hold, in lowercase. A finished file gives up its lock file
// but stays here, so that no other task takes it while this one still works
static HELD: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

fn held_key(output: &Path) -> String {
    output.to_string_lossy().to_lowercase()
}

pub(super) struct OutputClaim {
    pub(super) output: PathBuf,
    lock: Option<(PathBuf, File)>,
    // Reopened for articles that could not be fetched, the name goes back when the run ends
    pub(super) was_finished: bool,
}

impl OutputClaim {
    // A post can have more files than a process may hold open
    pub(super) fn release_lock(&mut self) {
        let Some((path, file)) = self.lock.take() else {
            return;
        };
        // Windows cannot tell whether a file it has open was replaced, so it keeps the lock files
        if cfg!(unix) {
            let _ = fs::remove_file(&path);
            if let Some(directory) = path.parent() {
                let _ = fs::remove_dir(directory);
            }
        }
        drop(file);
    }
}

impl Drop for OutputClaim {
    fn drop(&mut self) {
        if self.was_finished && !self.output.exists() {
            let _ = fs::rename(partial_path(&self.output), &self.output);
        }
        self.release_lock();
        HELD.lock().remove(&held_key(&self.output));
    }
}

#[derive(Debug, PartialEq)]
enum Slot {
    Free,
    // The resume file of this very post
    Ours,
    Taken,
}

fn exists(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("inspect Usenet output {}: {error}", path.display())),
    }
}

fn inspect(output: &Path, manifest: &str) -> Result<Slot, String> {
    let sidecar_path = resume_sidecar_path(output);
    let fail = |error| {
        let path = sidecar_path.display();
        format!("read Usenet resume metadata {path}: {error}")
    };
    let is_unclaimed = match fs::symlink_metadata(&sidecar_path) {
        Ok(metadata) if metadata.is_file() => {
            match ResumeSidecar::parse(&fs::read(&sidecar_path).map_err(fail)?) {
                Some(stored) if stored.belongs_to(manifest) => return Ok(Slot::Ours),
                Some(_) => false,
                None => true,
            }
        }
        Ok(_) => false,
        Err(error) if error.kind() == ErrorKind::NotFound => true,
        Err(error) => return Err(fail(error)),
    };
    if is_unclaimed && !exists(output)? && !exists(&partial_path(output))? {
        return Ok(Slot::Free);
    }
    Ok(Slot::Taken)
}

fn lock_path(output: &Path) -> Result<PathBuf, String> {
    let (Some(parent), Some(name)) = (output.parent(), output.file_name()) else {
        return Err(format!(
            "Usenet output has no filename: {}",
            output.display()
        ));
    };
    let name = name.to_string_lossy().to_lowercase();
    let digest = hex::encode(Sha256::digest(name.as_bytes()));
    Ok(parent.join(LOCK_DIR).join(format!("{digest}.lock")))
}

// A lock on a file that its last owner removed meanwhile holds nobody back
#[cfg(unix)]
fn is_still_there(lock: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    matches!((lock.metadata(), fs::metadata(path)), (Ok(a), Ok(b)) if a.ino() == b.ino())
}

#[cfg(not(unix))]
fn is_still_there(_lock: &File, _path: &Path) -> bool {
    true
}

fn lock(output: &Path) -> Result<Option<OutputClaim>, String> {
    let lock_path = lock_path(output)?;
    let fail =
        |error: std::io::Error| format!("lock Usenet output {}: {error}", lock_path.display());
    for _ in 0..100 {
        let directory = lock_path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(directory).map_err(fail)?;
        let file = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path);
        let file = match file {
            Ok(file) => file,
            // The folder went away with the last lock in it
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(fail(error)),
        };
        match file.try_lock() {
            Ok(()) if is_still_there(&file, &lock_path) => {
                if !HELD.lock().insert(held_key(output)) {
                    return Ok(None);
                }
                return Ok(Some(OutputClaim {
                    output: output.to_path_buf(),
                    lock: Some((lock_path, file)),
                    was_finished: false,
                }));
            }
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(fail(error)),
        }
    }
    Ok(None)
}

fn try_claim(
    output: &Path,
    manifest: &str,
    may_resume: bool,
) -> Result<Option<OutputClaim>, String> {
    let is_usable = |slot| slot == Slot::Free || (may_resume && slot == Slot::Ours);
    if HELD.lock().contains(&held_key(output)) || !is_usable(inspect(output, manifest)?) {
        return Ok(None);
    }
    let Some(claim) = lock(output)? else {
        return Ok(None);
    };
    // Another task may have written here before the lock was ours
    Ok(is_usable(inspect(output, manifest)?).then_some(claim))
}

fn claim_in(destination: &Path, name: &str, manifest: &str) -> Result<OutputClaim, String> {
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .and_then(|v| v.to_str())
        .unwrap_or("download");
    let extension = path.extension().and_then(|v| v.to_str());
    let numbered = (1..10_000u32).map(|index| match extension {
        Some(extension) => format!("{stem} ({index}).{extension}"),
        None => format!("{stem} ({index})"),
    });
    for candidate in std::iter::once(name.to_string()).chain(numbered) {
        if let Some(claim) = try_claim(&destination.join(candidate), manifest, true)? {
            return Ok(claim);
        }
    }
    for _ in 0..100 {
        let random = risuko_util::format_uuid_v4_simple(rand::random());
        let candidate = destination.join(format!("{name}.{random}"));
        if let Some(claim) = try_claim(&candidate, manifest, false)? {
            return Ok(claim);
        }
    }
    Err(format!(
        "could not allocate a Usenet output path for {name:?}"
    ))
}

pub(super) async fn claim_output(
    destination: &Path,
    name: &str,
    manifest: &str,
) -> Result<OutputClaim, String> {
    let (destination, name, manifest) = (
        destination.to_path_buf(),
        name.to_string(),
        manifest.to_string(),
    );
    tokio::task::spawn_blocking(move || claim_in(&destination, &name, &manifest))
        .await
        .map_err(|error| format!("reserve Usenet output: {error}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(dir: &Path, name: &str) -> OutputClaim {
        claim_in(dir, name, "post").unwrap()
    }

    #[test]
    fn two_tasks_get_different_names_and_case_does_not_separate_them() {
        let dir = tempfile::tempdir().unwrap();
        let first = claim(dir.path(), "A.bin");
        let second = claim(dir.path(), "A.bin");
        let third = claim(dir.path(), "a.bin");
        assert_eq!(first.output, dir.path().join("A.bin"));
        assert_eq!(second.output, dir.path().join("A (1).bin"));
        assert_ne!(
            third.output.to_string_lossy().to_lowercase(),
            first.output.to_string_lossy().to_lowercase()
        );
    }

    #[test]
    fn a_finished_name_stays_held_without_its_lock_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = claim(dir.path(), "a.bin");
        first.release_lock();
        assert_eq!(
            claim(dir.path(), "a.bin").output,
            dir.path().join("a (1).bin")
        );
        drop(first);
        assert_eq!(claim(dir.path(), "a.bin").output, dir.path().join("a.bin"));
    }

    #[cfg(unix)]
    #[test]
    fn the_lock_folder_leaves_with_the_last_claim() {
        let dir = tempfile::tempdir().unwrap();
        let first = claim(dir.path(), "a.bin");
        let second = claim(dir.path(), "b.bin");
        drop(first);
        assert!(dir.path().join(LOCK_DIR).exists());
        drop(second);
        assert!(!dir.path().join(LOCK_DIR).exists());
    }

    #[test]
    fn a_name_is_resumed_only_by_the_post_that_wrote_it() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("a.bin");
        assert_eq!(inspect(&output, "post").unwrap(), Slot::Free);
        fs::write(&output, b"theirs").unwrap();
        assert_eq!(inspect(&output, "post").unwrap(), Slot::Taken);
        let stored = ResumeSidecar::new("post".into());
        fs::write(
            resume_sidecar_path(&output),
            serde_json::to_vec(&stored).unwrap(),
        )
        .unwrap();
        assert_eq!(inspect(&output, "post").unwrap(), Slot::Ours);
        assert_eq!(inspect(&output, "other").unwrap(), Slot::Taken);
        fs::remove_file(&output).unwrap();
        fs::write(resume_sidecar_path(&output), b"{truncated").unwrap();
        assert_eq!(inspect(&output, "post").unwrap(), Slot::Free);
        fs::remove_file(resume_sidecar_path(&output)).unwrap();
        fs::create_dir(resume_sidecar_path(&output)).unwrap();
        assert_eq!(inspect(&output, "post").unwrap(), Slot::Taken);
        #[cfg(unix)]
        {
            let linked = dir.path().join("b.bin");
            std::os::unix::fs::symlink(dir.path().join("nowhere"), resume_sidecar_path(&linked))
                .unwrap();
            assert_eq!(inspect(&linked, "post").unwrap(), Slot::Taken);
        }
    }
}
