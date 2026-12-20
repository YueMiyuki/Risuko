use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

const PART_SUFFIX: &str = ".part";
const PART_CLAIM_WAIT: Duration = Duration::from_secs(5);
const PART_CLAIM_POLL: Duration = Duration::from_millis(50);
const MAX_NUMBERED_NAMES: u32 = 1000;
// Not a name the sweep of stale temporary files takes, as what waits under it can be another program's
const ASIDE_PREFIX: &str = ".risuko-aside-";
pub(crate) const RESERVED_PARTS_OPTION: &str = "risuko-reserved-parts";

pub(crate) struct PartClaim {
    key: PathBuf,
}

struct MadePart {
    path: PathBuf,
    id: Option<super::rpc_paths::FileIdentity>,
}

#[derive(Default)]
struct ActivePart {
    has_writer: bool,
    made: Option<MadePart>,
}

static ACTIVE_PARTS: LazyLock<Mutex<HashMap<PathBuf, ActivePart>>> =
    LazyLock::new(Default::default);

fn active_parts() -> std::sync::MutexGuard<'static, HashMap<PathBuf, ActivePart>> {
    ACTIVE_PARTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn is_part_claimed(path: &Path) -> bool {
    let key = claim_key(path);
    active_parts().contains_key(&key)
}

// A first write can still be on its way when its claim is let go, so a staging file that has had a writer stays even while it is empty
pub(crate) fn writing(part_path: &Path) {
    let key = claim_key(part_path);
    if let Some(part) = active_parts().get_mut(&key) {
        part.has_writer = true;
    }
}

// What was made for a claim and never written to goes with it. Nothing of a record is touched, as one is written only ahead of the first bytes and by what writes them
fn remove_unused_made(key: &Path) {
    let made = active_parts()
        .get_mut(key)
        .filter(|part| !part.has_writer)
        .and_then(|part| part.made.take());
    if let Some(made) = made.filter(MadePart::is_still_empty) {
        made.gives_up_the_name();
    }
}

fn fold_component(name: &std::ffi::OsStr) -> std::ffi::OsString {
    #[cfg(any(target_os = "macos", windows))]
    {
        std::ffi::OsString::from(name.to_string_lossy().to_lowercase())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        name.to_os_string()
    }
}

fn lexically_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::Prefix(p) => out.push(p.as_os_str()),
            std::path::Component::RootDir => out.push(comp.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => match out.components().next_back() {
                Some(std::path::Component::Normal(_)) => {
                    out.pop();
                }
                Some(std::path::Component::RootDir | std::path::Component::Prefix(_)) => {}
                _ => out.push(comp.as_os_str()),
            },
            std::path::Component::Normal(name) => out.push(fold_component(name)),
        }
    }
    out
}

pub(crate) fn normalized_path_key(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut existing = path;
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            return lexically_normalize(path);
        };
        missing.push(name);
        let Some(parent) = existing.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return lexically_normalize(path);
        };
        existing = parent;
    }
    let mut full = existing
        .canonicalize()
        .unwrap_or_else(|_| existing.to_path_buf());
    for part in missing.into_iter().rev() {
        full.push(part);
    }
    lexically_normalize(&full)
}

fn claim_key(path: &Path) -> PathBuf {
    normalized_path_key(path)
}

#[cfg(test)]
pub(crate) fn has_writer(part_path: &Path) -> bool {
    let key = claim_key(part_path);
    active_parts().get(&key).is_some_and(|part| part.has_writer)
}

impl PartClaim {
    pub(crate) fn acquire(path: &Path) -> Result<Self, String> {
        let key = claim_key(path);
        let mut active = active_parts();
        if active.contains_key(&key) {
            return Err(format!(
                "Another active download is already writing {}",
                path.display()
            ));
        }
        active.insert(key.clone(), ActivePart::default());
        Ok(Self { key })
    }

    // A name only found free can be another program's file by the time it is written, so the file is made along with the claim
    fn making(self, part_path: &Path) -> Option<Self> {
        match make(&self.key, part_path) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
            // Where no file can be made yet, as in a folder the download has still to make, the claim stands without one
            _ => Some(self),
        }
    }
}

fn make(key: &Path, part_path: &Path) -> std::io::Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(part_path)?;
    let made = MadePart {
        path: part_path.to_path_buf(),
        id: super::rpc_paths::identity_of(&file),
    };
    if let Some(part) = active_parts().get_mut(key) {
        part.made = Some(made);
    }
    Ok(file)
}

// A body kept for a later attempt goes only into a file that is this claim's, told by the open file and not by its name: one made just now under a name nothing had, or the empty one made along with the claim
pub(crate) fn open_own_empty(part_path: &Path) -> Option<std::fs::File> {
    let key = claim_key(part_path);
    match make(&key, part_path) {
        Ok(file) => return Some(file),
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return None,
        Err(_) => {}
    }
    let made = active_parts()
        .get(&key)
        .filter(|part| !part.has_writer)
        .and_then(|part| part.made.as_ref()?.id)?;
    let mut reopen = std::fs::OpenOptions::new();
    reopen.write(true);
    // A pipe put under the name would hold the open until something read from it
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut reopen, libc::O_NONBLOCK);
    let file = reopen.open(part_path).ok()?;
    let is_made = super::rpc_paths::identity_of(&file) == Some(made)
        && file
            .metadata()
            .is_ok_and(|part| part.is_file() && part.len() == 0);
    is_made.then_some(file)
}

impl MadePart {
    // The name can have gone to another program's file once this one's was given its own, and that one is not the claim's to remove
    fn is_empty_at(&self, path: &Path) -> bool {
        let empty = |part: std::fs::Metadata| part.is_file() && part.len() == 0;
        std::fs::symlink_metadata(path).is_ok_and(empty)
            && self.id.is_some()
            && super::rpc_paths::file_identity(path) == self.id
    }

    fn is_still_empty(&self) -> bool {
        self.is_empty_at(&self.path)
    }

    // Another program's file can take the name after the look at it, so the file is moved to a name nothing else knows, looked at again there, and put back when it is another's
    fn gives_up_the_name(&self) -> bool {
        let aside = aside_path(&self.path);
        // The move takes whatever is under the name in one step, and the random name it goes to has nothing under it to replace
        if std::fs::rename(&self.path, &aside).is_err() {
            return false;
        }
        if self.is_empty_at(&aside) {
            let _ = std::fs::remove_file(&aside);
            return true;
        }
        if !super::util::rename_to_free_name(&aside, &self.path) {
            tracing::warn!(
                "{} is not this download's and its name was taken before it could be put back, it is kept as {}",
                self.path.display(),
                aside.display()
            );
        }
        false
    }
}

fn aside_path(path: &Path) -> PathBuf {
    let name = format!(
        "{ASIDE_PREFIX}{}-{:016x}",
        std::process::id(),
        rand::random::<u64>()
    );
    path.with_file_name(name)
}

impl Drop for PartClaim {
    fn drop(&mut self) {
        // The file goes before another download can claim the name
        remove_unused_made(&self.key);
        active_parts().remove(&self.key);
    }
}

pub(crate) struct RenamedPart {
    pub filename: String,
    pub part_path: PathBuf,
}

fn part_listed(options: &Map<String, Value>, part_path: &Path) -> bool {
    let target = normalized_path_key(part_path);
    options
        .get(RESERVED_PARTS_OPTION)
        .and_then(Value::as_array)
        .is_some_and(|parts| {
            parts
                .iter()
                .filter_map(Value::as_str)
                .any(|reserved| normalized_path_key(Path::new(reserved)) == target)
        })
}

fn part_reserved_elsewhere(options: &Map<String, Value>, part_path: &Path) -> bool {
    part_path.exists() && part_listed(options, part_path)
}

async fn claim_part(
    part_path: &Path,
    cancel_token: &CancellationToken,
) -> Result<PartClaim, String> {
    let deadline = tokio::time::Instant::now() + PART_CLAIM_WAIT;
    loop {
        match PartClaim::acquire(part_path) {
            Ok(claim) => return Ok(claim),
            Err(e) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(e);
                }
                tokio::select! {
                    _ = cancel_token.cancelled() => return Err(e),
                    _ = tokio::time::sleep(PART_CLAIM_POLL) => {}
                }
            }
        }
    }
}

fn claim_numbered_part(dir_path: &Path, filename: &str) -> Option<(RenamedPart, PartClaim)> {
    let name = filename.strip_suffix(PART_SUFFIX).unwrap_or(filename);
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    };
    (1..=MAX_NUMBERED_NAMES).find_map(|n| {
        let numbered = format!("{stem}.{n}{ext}");
        let part_path = dir_path.join(format!("{numbered}{PART_SUFFIX}"));
        if part_path.exists() || dir_path.join(&numbered).exists() {
            return None;
        }
        let claim = PartClaim::acquire(&part_path).ok()?.making(&part_path)?;
        Some((
            RenamedPart {
                filename: numbered,
                part_path,
            },
            claim,
        ))
    })
}

pub(crate) async fn claim_or_rename(
    dir_path: &Path,
    filename: &str,
    part_path: &Path,
    options: &Map<String, Value>,
    auto_rename: bool,
    cancel_token: &CancellationToken,
) -> Result<(PartClaim, Option<RenamedPart>), String> {
    let of_another = || {
        format!(
            "{} belongs to another unfinished download",
            part_path.display()
        )
    };
    let claimed = if part_reserved_elsewhere(options, part_path) {
        Err(of_another())
    } else {
        match claim_part(part_path, cancel_token).await {
            // A reserved name that nothing has yet is made along with its claim, as what turns up there afterwards is not this download's either
            Ok(claim) if part_listed(options, part_path) => {
                claim.making(part_path).ok_or_else(of_another)
            }
            claimed => claimed,
        }
    };
    match claimed {
        Ok(claim) => Ok((claim, None)),
        Err(e) if !auto_rename || cancel_token.is_cancelled() => Err(e),
        Err(e) => {
            let (renamed, claim) = claim_numbered_part(dir_path, filename).ok_or(e)?;
            tracing::info!(
                "{filename:?} is being written by another download, saving as {:?}",
                renamed.filename
            );
            Ok((claim, Some(renamed)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn part_claim_refuses_a_second_writer_until_released() {
        let path = PathBuf::from("/claim-test/file.bin.part");
        let first = PartClaim::acquire(&path).unwrap();
        assert!(PartClaim::acquire(&path).is_err());
        assert!(PartClaim::acquire(&PathBuf::from("/claim-test/other.part")).is_ok());
        drop(first);
        assert!(PartClaim::acquire(&path).is_ok());
    }

    #[test]
    fn part_claim_treats_equivalent_paths_as_one() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("downloads");
        std::fs::create_dir(&sub).unwrap();
        let direct = sub.join("file.bin.part");
        let dotted = sub.join("..").join("downloads").join("file.bin.part");
        let first = PartClaim::acquire(&direct).unwrap();
        assert!(PartClaim::acquire(&dotted).is_err());
        drop(first);
        let second = PartClaim::acquire(&dotted).unwrap();
        assert!(PartClaim::acquire(&direct).is_err());
        drop(second);
        assert!(PartClaim::acquire(&direct).is_ok());
    }

    #[test]
    fn part_claim_folds_name_case_where_the_filesystem_does() {
        let dir = tempfile::tempdir().unwrap();
        let first = PartClaim::acquire(&dir.path().join("Setup.exe.part")).unwrap();
        let second = PartClaim::acquire(&dir.path().join("setup.exe.part"));
        assert_eq!(second.is_err(), cfg!(any(target_os = "macos", windows)));
        drop(first);
    }

    #[tokio::test(start_paused = true)]
    async fn a_claimed_part_is_waited_for_then_given_up_on() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("file.bin.part");
        let cancel = CancellationToken::new();

        let held = PartClaim::acquire(&part).unwrap();
        let waiter = tokio::spawn({
            let (part, cancel) = (part.clone(), cancel.clone());
            async move { claim_part(&part, &cancel).await.is_ok() }
        });
        tokio::time::sleep(PART_CLAIM_WAIT / 2).await;
        drop(held);
        assert!(waiter.await.unwrap());

        let _held = PartClaim::acquire(&part).unwrap();
        assert!(claim_part(&part, &cancel).await.is_err());
    }

    #[test]
    fn a_part_is_reserved_only_while_it_exists_and_is_listed() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("file.bin.part");
        let mut options = Map::new();
        options.insert(
            RESERVED_PARTS_OPTION.into(),
            serde_json::json!([part.to_string_lossy()]),
        );
        assert!(!part_reserved_elsewhere(&options, &part));
        std::fs::write(&part, b"theirs").unwrap();
        assert!(part_reserved_elsewhere(&options, &part));
        assert!(!part_reserved_elsewhere(&Map::new(), &part));
    }

    #[test]
    fn a_numbered_name_skips_names_that_are_taken() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path();
        std::fs::write(dir_path.join("file.1.bin"), b"done").unwrap();
        std::fs::write(dir_path.join("file.2.bin.part"), b"paused").unwrap();
        let _active = PartClaim::acquire(&dir_path.join("file.3.bin.part")).unwrap();

        let (renamed, _claim) = claim_numbered_part(dir_path, "file.bin").unwrap();
        assert_eq!(renamed.filename, "file.4.bin");
        assert_eq!(renamed.part_path, dir_path.join("file.4.bin.part"));
        assert!(PartClaim::acquire(&renamed.part_path).is_err());

        let (bare, _claim) = claim_numbered_part(dir_path, "download").unwrap();
        assert_eq!(bare.filename, "download.1");
    }

    #[test]
    fn a_numbered_name_is_made_along_with_its_claim() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path();

        let (first, claim) = claim_numbered_part(dir_path, "file.bin").unwrap();
        assert_eq!(std::fs::read(&first.part_path).unwrap(), b"");
        drop(claim);
        assert!(!first.part_path.exists(), "left behind with nothing in it");

        let (again, claim) = claim_numbered_part(dir_path, "file.bin").unwrap();
        assert_eq!(again.filename, "file.1.bin");
        std::fs::write(&again.part_path, b"begun").unwrap();
        drop(claim);
        assert_eq!(std::fs::read(&again.part_path).unwrap(), b"begun");

        let claim = PartClaim::acquire(&dir_path.join("taken.part")).unwrap();
        std::fs::write(dir_path.join("taken.part"), b"").unwrap();
        assert!(
            claim.making(&dir_path.join("taken.part")).is_none(),
            "a file that is there is another's"
        );
        let nowhere = dir_path.join("not-made-yet").join("file.1.bin.part");
        let claim = PartClaim::acquire(&nowhere).unwrap();
        assert!(claim.making(&nowhere).is_some());
    }

    #[test]
    fn a_made_file_with_a_writer_or_another_in_its_place_outlives_the_claim() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("file.bin.part");

        let claim = PartClaim::acquire(&part).unwrap().making(&part).unwrap();
        writing(&part);
        drop(claim);
        assert!(part.exists(), "a first write may still be on its way");
        std::fs::remove_file(&part).unwrap();

        let claim = PartClaim::acquire(&part).unwrap().making(&part).unwrap();
        std::fs::rename(&part, dir.path().join("file.bin")).unwrap();
        std::fs::write(&part, b"").unwrap();
        drop(claim);
        assert!(part.exists(), "another program's file took the name");

        writing(&part);
        assert!(!is_part_claimed(&part));
    }

    #[test]
    fn a_file_that_takes_the_name_after_the_look_at_it_is_put_back() {
        use crate::engine::rpc_paths::file_identity;
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("file.bin.part");
        std::fs::write(&part, b"").unwrap();
        let made = MadePart {
            path: part.clone(),
            id: file_identity(&part),
        };
        std::fs::rename(&part, dir.path().join("file.bin")).unwrap();
        std::fs::write(&part, b"").unwrap();
        let of_another = file_identity(&part);

        assert!(!made.gives_up_the_name());
        assert_eq!(file_identity(&part), of_another);
        let left = || std::fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(left(), 2, "nothing stays under the other name");

        let made = MadePart {
            path: part.clone(),
            id: of_another,
        };
        assert_eq!(made.gives_up_the_name(), of_another.is_some());
        assert_eq!(part.exists(), of_another.is_none());
        assert_eq!(left(), 2 - usize::from(of_another.is_some()));

        let _ = std::fs::remove_file(&part);
        std::fs::create_dir(&part).unwrap();
        std::fs::write(part.join("kept"), b"data").unwrap();
        assert!(!made.gives_up_the_name());
        assert_eq!(std::fs::read(part.join("kept")).unwrap(), b"data");
        assert_eq!(left(), 2);

        let aside = aside_path(&part);
        let name = aside.file_name().unwrap().to_str().unwrap();
        assert_eq!(aside.parent(), part.parent());
        assert!(!crate::traits::is_swept_when_stale(name));
    }

    #[test]
    fn only_a_file_that_is_the_claims_is_opened_for_a_kept_body() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("file.bin.part");
        let claim = PartClaim::acquire(&part).unwrap().making(&part).unwrap();
        assert!(open_own_empty(&part).is_some(), "made along with the claim");

        std::fs::rename(&part, dir.path().join("file.bin")).unwrap();
        std::fs::write(&part, b"").unwrap();
        assert!(open_own_empty(&part).is_none(), "another program's file");
        drop(claim);
        assert!(part.exists());

        std::fs::remove_file(&part).unwrap();
        let claim = PartClaim::acquire(&part).unwrap();
        assert!(open_own_empty(&part).is_some(), "made under a free name");
        assert!(
            open_own_empty(&part).is_some(),
            "still the claim's and empty"
        );
        std::fs::write(&part, b"bytes").unwrap();
        assert!(open_own_empty(&part).is_none(), "no longer empty");
        drop(claim);
        assert!(part.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_under_the_name_does_not_hold_the_open() {
        use std::os::unix::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("file.bin.part");
        let claim = PartClaim::acquire(&part).unwrap().making(&part).unwrap();
        std::fs::remove_file(&part).unwrap();
        let made = std::process::Command::new("mkfifo").arg(&part).status();
        assert!(made.unwrap().success());

        let (sender, receiver) = std::sync::mpsc::channel();
        let asked = part.clone();
        std::thread::spawn(move || sender.send(open_own_empty(&asked).is_some()));
        let opened = receiver.recv_timeout(std::time::Duration::from_secs(10));
        let _reader = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&part);
        assert_eq!(opened, Ok(false));
        drop(claim);
        assert!(part.exists());
    }

    #[tokio::test(start_paused = true)]
    async fn a_reserved_name_that_nothing_has_is_made_along_with_its_claim() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path();
        let part = dir_path.join("file.bin.part");
        let cancel = CancellationToken::new();
        let mut reserved = Map::new();
        reserved.insert(
            RESERVED_PARTS_OPTION.into(),
            serde_json::json!([part.to_string_lossy()]),
        );

        let (claim, renamed) =
            claim_or_rename(dir_path, "file.bin", &part, &reserved, true, &cancel)
                .await
                .unwrap();
        assert!(renamed.is_none());
        assert_eq!(std::fs::read(&part).unwrap(), b"");
        drop(claim);
        assert!(!part.exists(), "left behind with nothing in it");

        let (_claim, renamed) =
            claim_or_rename(dir_path, "file.bin", &part, &Map::new(), true, &cancel)
                .await
                .unwrap();
        assert!(renamed.is_none());
        assert!(!part.exists(), "made for a name that is not reserved");
    }

    #[tokio::test(start_paused = true)]
    async fn a_reserved_or_busy_part_is_renamed_or_refused() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path();
        let part = dir_path.join("file.bin.part");
        let cancel = CancellationToken::new();
        let none = Map::new();

        let (claim, renamed) = claim_or_rename(dir_path, "file.bin", &part, &none, true, &cancel)
            .await
            .unwrap();
        assert!(renamed.is_none());

        let (_second, renamed) = claim_or_rename(dir_path, "file.bin", &part, &none, true, &cancel)
            .await
            .unwrap();
        assert_eq!(renamed.unwrap().filename, "file.1.bin");
        assert!(
            claim_or_rename(dir_path, "file.bin", &part, &none, false, &cancel)
                .await
                .is_err()
        );
        drop(claim);

        std::fs::write(&part, b"paused").unwrap();
        let mut reserved = Map::new();
        reserved.insert(
            RESERVED_PARTS_OPTION.into(),
            serde_json::json!([part.to_string_lossy()]),
        );
        let (_third, renamed) =
            claim_or_rename(dir_path, "file.bin", &part, &reserved, true, &cancel)
                .await
                .unwrap();
        assert_eq!(renamed.unwrap().filename, "file.2.bin");
        assert!(
            claim_or_rename(dir_path, "file.bin", &part, &reserved, false, &cancel)
                .await
                .is_err()
        );
    }
}
