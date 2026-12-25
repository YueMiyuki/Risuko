use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::task::{DownloadFile, DownloadTask, TaskKind, TaskStatus};
use super::usenet_pipeline;

const PART_SUFFIX: &str = ".part";
const PART_CLAIM_WAIT: Duration = Duration::from_secs(5);
const PART_CLAIM_POLL: Duration = Duration::from_millis(50);
const MAX_NUMBERED_NAMES: u32 = 1000;
pub(crate) const RESERVED_PARTS_OPTION: &str = "risuko-reserved-parts";

pub(crate) struct PartClaim(PathBuf);

pub struct PathClaims {
    paths: HashSet<PathBuf>,
    unfinished: HashSet<PathBuf>,
}

#[derive(Default)]
pub struct UsedPaths {
    pub finished: Vec<String>,
    pub unfinished: Vec<String>,
    pub parts: Vec<String>,
}

fn strip_part(s: &str) -> Option<&str> {
    #[cfg(any(target_os = "macos", target_os = "android", windows))]
    let stem = {
        let cut = s.len().checked_sub(PART_SUFFIX.len())?;
        s.get(cut..)
            .filter(|tail| tail.eq_ignore_ascii_case(PART_SUFFIX))
            .map(|_| &s[..cut])
    };
    #[cfg(not(any(target_os = "macos", target_os = "android", windows)))]
    let stem = s.strip_suffix(PART_SUFFIX);
    stem.filter(|stem| !stem.is_empty() && !stem.ends_with(['/', '\\']))
}

impl PathClaims {
    pub fn new(used: UsedPaths) -> Self {
        let key = |path: &str| normalized_path_key(Path::new(path));
        let unfinished: HashSet<PathBuf> = used.unfinished.iter().map(|path| key(path)).collect();
        let stems = used.unfinished.iter().filter_map(|path| strip_part(path));
        let parts = used.parts.iter().map(|path| {
            let name = strip_part(path).unwrap_or(path);
            key(&format!("{name}{PART_SUFFIX}"))
        });
        let mut paths = unfinished.clone();
        paths.extend(used.finished.iter().map(|path| key(path)));
        paths.extend(stems.map(key).chain(parts));
        Self { paths, unfinished }
    }

    pub fn claims(&self, path: &Path) -> bool {
        self.paths.contains(&normalized_path_key(path))
            || strip_part(&path.to_string_lossy()).is_some_and(|stem| {
                let key = normalized_path_key(Path::new(stem));
                self.unfinished.contains(&key)
            })
    }

    pub fn claims_within(&self, folder: &Path) -> bool {
        let key = normalized_path_key(folder);
        self.claims(folder) || self.paths.iter().any(|path| path.starts_with(&key))
    }
}

enum Hold {
    Nothing,
    Part,
    Finished,
    Unfinished,
}

fn hold_on_file(task: &DownloadTask, file: &DownloadFile) -> Hold {
    let has_begun = task.status == TaskStatus::Active || task.completed_length > 0;
    match task.kind {
        _ if task.status == TaskStatus::Removed => Hold::Nothing,
        _ if task.status == TaskStatus::Complete => Hold::Finished,
        TaskKind::Torrent => {
            if task.status == TaskStatus::Error && !task.has_initialized_bt_files() {
                Hold::Nothing
            } else {
                Hold::Unfinished
            }
        }
        TaskKind::Ed2k if task.seeder => Hold::Finished,
        TaskKind::Metalink | TaskKind::Usenet if file.has_all_bytes() => Hold::Finished,
        TaskKind::Ed2k
        | TaskKind::Adc
        | TaskKind::Gnutella
        | TaskKind::G2
        | TaskKind::Usenet
        | TaskKind::Slsk => Hold::Part,
        _ if !has_begun => Hold::Nothing,
        TaskKind::Media => Hold::Unfinished,
        TaskKind::Http | TaskKind::Ftp | TaskKind::M3u8 | TaskKind::Metalink => Hold::Part,
    }
}

pub struct DeletedTasks {
    pub gids: Vec<String>,
    pub downloads: Vec<DeletedDownload>,
}

pub struct DeletedDownload {
    pub replaces_files: bool,
    pub created_at: u64,
    pub info_hash: Option<String>,
    pub paths: Vec<String>,
}

impl DeletedDownload {
    fn replaced_the_file_of(&self, task: &DownloadTask) -> bool {
        let shares_it = match (&self.info_hash, &task.info_hash) {
            (Some(mine), Some(theirs)) => !mine.eq_ignore_ascii_case(theirs),
            (None, None) => false,
            _ => true,
        };
        self.replaces_files && task.created_at < self.created_at && !shares_it
    }
}

impl DeletedTasks {
    pub(crate) fn paths_still_used(&self, tasks: &[DownloadTask]) -> UsedPaths {
        let final_name = |path: &str| {
            let name = strip_part(path).unwrap_or(path);
            lexically_normalize(Path::new(name))
        };
        let mut deleted: HashMap<PathBuf, Vec<&DeletedDownload>> = HashMap::new();
        for download in &self.downloads {
            for path in &download.paths {
                deleted.entry(final_name(path)).or_default().push(download);
            }
        }
        let deleted_names: HashSet<&OsStr> = deleted.keys().filter_map(|p| p.file_name()).collect();
        let shares_a_name = |path: &Path| {
            let mut parts = path.components();
            parts.any(|part| deleted_names.contains(part.as_os_str()))
        };

        let mut used = UsedPaths::default();
        for task in tasks.iter().filter(|task| !self.gids.contains(&task.gid)) {
            let stopped = matches!(task.status, TaskStatus::Error | TaskStatus::Complete);
            if task.kind == TaskKind::Slsk
                && !matches!(task.status, TaskStatus::Complete | TaskStatus::Removed)
            {
                if let Some(part) = task
                    .uris
                    .first()
                    .and_then(|uri| super::slsk::partial_path_for_uri(uri, &task.dir))
                {
                    let part_str = part.to_string_lossy().into_owned();
                    if !stopped || shares_a_name(&final_name(&part_str)) {
                        used.parts.push(part_str);
                    }
                }
                continue;
            }
            for file in task
                .files
                .iter()
                .filter(|file| !file.path.trim().is_empty())
            {
                let path = file.path.trim();
                let hold = hold_on_file(task, file);
                // The caller looks every path up on disk, and an old one may be on a drive that is gone
                if stopped {
                    let name = final_name(path);
                    let was_replaced = || {
                        let mut downloads = deleted.get(&name).into_iter().flatten();
                        downloads.any(|download| download.replaced_the_file_of(task))
                    };
                    if file.selected == "false"
                        || !shares_a_name(&name)
                        || (!matches!(hold, Hold::Part) && was_replaced())
                    {
                        continue;
                    }
                }
                match hold {
                    Hold::Nothing => {}
                    Hold::Finished => used.finished.push(path.to_string()),
                    Hold::Unfinished => used.unfinished.push(path.to_string()),
                    Hold::Part if task.kind == TaskKind::Usenet => {
                        let part = usenet_pipeline::partial_path(Path::new(path));
                        used.parts.push(part.to_string_lossy().into_owned());
                    }
                    Hold::Part => used.parts.push(path.to_string()),
                }
            }
        }
        used
    }
}

static ACTIVE_PARTS: LazyLock<Mutex<HashMap<PathBuf, CancellationToken>>> =
    LazyLock::new(Default::default);

pub fn is_part_claimed(path: &Path) -> bool {
    let key = claim_key(path);
    ACTIVE_PARTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains_key(&key)
}

pub fn is_part_claimed_within(folder: &Path) -> bool {
    let key = normalized_path_key(folder);
    ACTIVE_PARTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .keys()
        .any(|p| p.starts_with(&key))
}

pub(crate) fn fold_component(name: &OsStr) -> OsString {
    #[cfg(any(target_os = "macos", target_os = "android", windows))]
    {
        OsString::from(name.to_string_lossy().to_lowercase())
    }
    #[cfg(not(any(target_os = "macos", target_os = "android", windows)))]
    {
        name.to_os_string()
    }
}

pub(crate) fn lexically_normalize(path: &Path) -> PathBuf {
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

enum ClaimConflict {
    Running(String),
    Stopping(String),
}

impl ClaimConflict {
    fn into_message(self) -> String {
        match self {
            Self::Running(msg) | Self::Stopping(msg) => msg,
        }
    }
}

impl PartClaim {
    #[cfg(test)]
    pub(crate) fn acquire(path: &Path) -> Result<Self, String> {
        Self::acquire_for(path, &CancellationToken::new())
    }

    fn try_acquire_for(path: &Path, holder: &CancellationToken) -> Result<Self, ClaimConflict> {
        let key = claim_key(path);
        let mut active = ACTIVE_PARTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = active.get(&key) {
            let msg = format!(
                "Another active download is already writing {}",
                path.display()
            );
            return Err(if existing.is_cancelled() {
                ClaimConflict::Stopping(msg)
            } else {
                ClaimConflict::Running(msg)
            });
        }
        active.insert(key.clone(), holder.clone());
        Ok(Self(key))
    }

    fn acquire_for(path: &Path, holder: &CancellationToken) -> Result<Self, String> {
        Self::try_acquire_for(path, holder).map_err(ClaimConflict::into_message)
    }
}

impl Drop for PartClaim {
    fn drop(&mut self) {
        ACTIVE_PARTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.0);
    }
}

pub(crate) struct RenamedPart {
    pub filename: String,
    pub part_path: PathBuf,
}

fn part_reserved_elsewhere(options: &Map<String, Value>, part_path: &Path) -> bool {
    let target = normalized_path_key(part_path);
    part_path.exists()
        && options
            .get(RESERVED_PARTS_OPTION)
            .and_then(Value::as_array)
            .is_some_and(|parts| {
                parts
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|reserved| normalized_path_key(Path::new(reserved)) == target)
            })
}

async fn claim_part_inner(
    part_path: &Path,
    cancel_token: &CancellationToken,
    wait_for_running: bool,
) -> Result<PartClaim, String> {
    let deadline = tokio::time::Instant::now() + PART_CLAIM_WAIT;
    loop {
        match PartClaim::try_acquire_for(part_path, cancel_token) {
            Ok(claim) => return Ok(claim),
            Err(ClaimConflict::Running(e)) if !wait_for_running => return Err(e),
            Err(conflict) => {
                let e = conflict.into_message();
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

pub(crate) async fn claim_part(
    part_path: &Path,
    cancel_token: &CancellationToken,
) -> Result<PartClaim, String> {
    claim_part_inner(part_path, cancel_token, true).await
}

fn claim_numbered_part(
    dir_path: &Path,
    filename: &str,
    holder: &CancellationToken,
) -> Option<(RenamedPart, PartClaim)> {
    let name = strip_part(filename).unwrap_or(filename);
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
        let claim = PartClaim::acquire_for(&part_path, holder).ok()?;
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
    let claimed = if part_reserved_elsewhere(options, part_path) {
        Err(format!(
            "{} belongs to another unfinished download",
            part_path.display()
        ))
    } else {
        claim_part_inner(part_path, cancel_token, !auto_rename).await
    };
    match claimed {
        Ok(claim) => Ok((claim, None)),
        Err(e) if !auto_rename || cancel_token.is_cancelled() => Err(e),
        Err(e) => {
            let (renamed, claim) =
                claim_numbered_part(dir_path, filename, cancel_token).ok_or(e)?;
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
    fn a_claim_covers_a_file_its_partial_file_or_both() {
        let claims = PathClaims::new(UsedPaths {
            finished: vec!["/dl/c/done.bin".into()],
            unfinished: vec!["/dl/whole.bin".into(), "/dl/other.bin.part".into()],
            parts: vec!["/dl/a/film.mkv".into(), "/dl/a/song.mp3.part".into()],
        });
        let claimed = |path: &str| claims.claims(Path::new(path));
        assert!(claimed("/dl/whole.bin") && claimed("/dl/whole.bin.part"));
        assert!(claimed("/dl/other.bin") && claimed("/dl/other.bin.part"));
        assert!(claimed("/dl/a/film.mkv.part") && !claimed("/dl/a/film.mkv"));
        assert!(claimed("/dl/a/song.mp3.part") && !claimed("/dl/a/song.mp3"));
        assert!(claimed("/dl/c/done.bin") && !claimed("/dl/c/done.bin.part"));
        for folder in ["/dl/a", "/dl/c"] {
            assert!(claims.claims_within(Path::new(folder)), "{folder}");
        }
        assert!(!claims.claims_within(Path::new("/dl/b")));
    }

    fn kept_of(kind: TaskKind, status: TaskStatus, bytes: u64, path: &str) -> PathClaims {
        let task = DownloadTask {
            gid: "other".into(),
            kind,
            status,
            completed_length: bytes,
            files: vec![DownloadFile {
                index: "1".into(),
                path: path.into(),
                length: "10".into(),
                completed_length: bytes.to_string(),
                selected: "true".into(),
                uris: Vec::new(),
            }],
            ..Default::default()
        };
        let deleted = DeletedTasks {
            gids: Vec::new(),
            downloads: vec![DeletedDownload {
                replaces_files: false,
                created_at: 1,
                info_hash: None,
                paths: vec![path.into()],
            }],
        };
        PathClaims::new(deleted.paths_still_used(&[task]))
    }

    #[test]
    fn a_task_keeps_only_what_it_has_written() {
        use TaskKind::{
            Adc, Ed2k, Ftp, Gnutella, Http, M3u8, Media, Metalink, Torrent, Usenet, G2,
        };
        use TaskStatus::{Active, Complete, Error, Paused, Removed, Scheduled, Waiting};
        const NOTHING: [bool; 2] = [false, false];
        const FILE: [bool; 2] = [true, false];
        const PART: [bool; 2] = [false, true];
        const BOTH: [bool; 2] = [true, true];
        let kept = |kind, status, bytes| {
            let claims = kept_of(kind, status, bytes, "/dl/film.mkv");
            ["/dl/film.mkv", "/dl/film.mkv.part"].map(|path| claims.claims(Path::new(path)))
        };

        for kind in [
            Http, Ftp, M3u8, Metalink, Ed2k, Adc, Gnutella, G2, Usenet, Media, Torrent,
        ] {
            assert_eq!(kept(kind, Complete, 10), FILE, "{kind:?}");
            assert_eq!(kept(kind, Removed, 5), NOTHING, "{kind:?}");
            for status in [Active, Waiting, Paused, Scheduled, Error] {
                let is_active = status == Active;
                let expected = match kind {
                    Torrent if status == Error => [NOTHING, BOTH],
                    Torrent => [BOTH, BOTH],
                    Media if is_active => [BOTH, BOTH],
                    Media => [NOTHING, BOTH],
                    Http | Ftp | M3u8 | Metalink if !is_active => [NOTHING, PART],
                    _ => [PART, PART],
                };
                let found = [0, 5].map(|bytes| kept(kind, status, bytes));
                assert_eq!(found, expected, "{kind:?} {status:?}");
            }
        }
        for kind in [Metalink, Usenet] {
            assert_eq!(kept(kind, Paused, 10), FILE, "{kind:?}");
        }
    }

    #[test]
    fn a_usenet_part_is_kept_under_the_name_it_has_on_disk() {
        let kept = kept_of(TaskKind::Usenet, TaskStatus::Paused, 5, "/dl/README");
        assert!(kept.claims(Path::new("/dl/README.download.part")));
        assert!(!kept.claims(Path::new("/dl/README")));
    }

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
        assert_eq!(
            second.is_err(),
            cfg!(any(target_os = "macos", target_os = "android", windows))
        );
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

    #[tokio::test(start_paused = true)]
    async fn only_a_cancelled_holder_is_waited_for_when_renaming_is_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path();
        let part = dir_path.join("file.bin.part");
        let holder = CancellationToken::new();
        let cancel = CancellationToken::new();
        let none = Map::new();
        let held = PartClaim::acquire_for(&part, &holder).unwrap();

        let started = tokio::time::Instant::now();
        let (_claim, renamed) = claim_or_rename(dir_path, "file.bin", &part, &none, true, &cancel)
            .await
            .unwrap();
        assert_eq!(renamed.unwrap().filename, "file.1.bin");
        assert_eq!(started.elapsed(), Duration::ZERO);

        holder.cancel();
        let release = tokio::spawn(async move {
            tokio::time::sleep(PART_CLAIM_WAIT / 2).await;
            drop(held);
        });
        let (_claim, renamed) = claim_or_rename(dir_path, "file.bin", &part, &none, true, &cancel)
            .await
            .unwrap();
        assert!(renamed.is_none());
        release.await.unwrap();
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

        let cancel = CancellationToken::new();
        let (renamed, _claim) = claim_numbered_part(dir_path, "file.bin", &cancel).unwrap();
        assert_eq!(renamed.filename, "file.4.bin");
        assert_eq!(renamed.part_path, dir_path.join("file.4.bin.part"));
        assert!(PartClaim::acquire(&renamed.part_path).is_err());

        let (bare, _claim) = claim_numbered_part(dir_path, "download", &cancel).unwrap();
        assert_eq!(bare.filename, "download.1");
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

    #[test]
    fn seeding_ed2k_holds_its_finished_file_until_removed() {
        for status in [TaskStatus::Active, TaskStatus::Paused] {
            let mut task = DownloadTask {
                gid: "ed2k-seeder".into(),
                kind: TaskKind::Ed2k,
                status,
                seeder: true,
                completed_length: 10,
                files: vec![DownloadFile {
                    index: "1".into(),
                    path: "/dl/shared.iso".into(),
                    length: "10".into(),
                    completed_length: "10".into(),
                    selected: "true".into(),
                    uris: Vec::new(),
                }],
                ..Default::default()
            };
            let deleted = DeletedTasks {
                gids: Vec::new(),
                downloads: vec![DeletedDownload {
                    replaces_files: false,
                    created_at: 1,
                    info_hash: None,
                    paths: vec!["/dl/shared.iso".into()],
                }],
            };
            let claims = PathClaims::new(deleted.paths_still_used(&[task.clone()]));
            assert!(claims.claims(Path::new("/dl/shared.iso")), "{status:?}");
            assert!(
                !claims.claims(Path::new("/dl/shared.iso.part")),
                "{status:?}"
            );

            task.status = TaskStatus::Removed;
            let claims = PathClaims::new(deleted.paths_still_used(&[task]));
            assert!(!claims.claims(Path::new("/dl/shared.iso")));
        }
    }

    #[test]
    fn deleting_a_torrent_does_not_treat_a_non_torrent_file_as_replaced() {
        let http_done = DownloadTask {
            gid: "http".into(),
            kind: TaskKind::Http,
            status: TaskStatus::Complete,
            created_at: 5,
            completed_length: 10,
            files: vec![DownloadFile {
                index: "1".into(),
                path: "/dl/pack.bin".into(),
                length: "10".into(),
                completed_length: "10".into(),
                selected: "true".into(),
                uris: Vec::new(),
            }],
            ..Default::default()
        };
        let bt_done = DownloadTask {
            gid: "bt".into(),
            kind: TaskKind::Torrent,
            status: TaskStatus::Complete,
            created_at: 5,
            info_hash: Some("aa".repeat(20)),
            completed_length: 10,
            files: vec![DownloadFile {
                index: "1".into(),
                path: "/dl/bt.bin".into(),
                length: "10".into(),
                completed_length: "10".into(),
                selected: "true".into(),
                uris: Vec::new(),
            }],
            ..Default::default()
        };
        let deleted_bt = DeletedDownload {
            replaces_files: true,
            created_at: 10,
            info_hash: Some("bb".repeat(20)),
            paths: vec!["/dl/pack.bin".into()],
        };
        let deleted_http = DeletedDownload {
            replaces_files: true,
            created_at: 10,
            info_hash: None,
            paths: vec!["/dl/bt.bin".into()],
        };
        assert!(!deleted_bt.replaced_the_file_of(&http_done));
        assert!(!deleted_http.replaced_the_file_of(&bt_done));
    }

    #[test]
    fn is_part_claimed_within_matches_nested_parts_only() {
        let dir = tempfile::tempdir().unwrap();
        let pack = dir.path().join("pack");
        let sibling = dir.path().join("pack2");
        std::fs::create_dir_all(pack.join("sub")).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();

        let claim = PartClaim::acquire(&pack.join("sub").join("a.bin.part")).unwrap();
        assert!(is_part_claimed_within(&pack));
        assert!(is_part_claimed_within(&pack.join("sub")));
        assert!(!is_part_claimed_within(&sibling));
        drop(claim);
        assert!(!is_part_claimed_within(&pack));
    }

    #[test]
    fn strip_part_ignores_bare_part_filenames_and_handles_case() {
        assert_eq!(strip_part(".part"), None);
        assert_eq!(strip_part("/dl/.part"), None);
        assert_eq!(strip_part("C:\\dl\\.part"), None);
        assert_eq!(strip_part("/dl/a.bin.part"), Some("/dl/a.bin"));
        let upper = strip_part("/dl/a.bin.PART");
        if cfg!(any(target_os = "macos", target_os = "android", windows)) {
            assert_eq!(upper, Some("/dl/a.bin"));
        } else {
            assert_eq!(upper, None);
        }

        let dir = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let (renamed, _claim) = claim_numbered_part(dir.path(), "movie.mkv.PART", &cancel).unwrap();
        if cfg!(any(target_os = "macos", target_os = "android", windows)) {
            assert_eq!(renamed.filename, "movie.1.mkv");
        } else {
            assert_eq!(renamed.filename, "movie.mkv.1.PART");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn claim_or_rename_stops_polling_if_a_running_holder_takes_over() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path();
        let part = dir_path.join("handover.bin.part");
        let stopping = CancellationToken::new();
        stopping.cancel();
        let first = PartClaim::acquire_for(&part, &stopping).unwrap();
        let runner = CancellationToken::new();
        let cancel = CancellationToken::new();
        let none = Map::new();

        let handover = tokio::spawn({
            let part = part.clone();
            let runner = runner.clone();
            async move {
                tokio::time::sleep(PART_CLAIM_POLL).await;
                drop(first);
                let _second = PartClaim::acquire_for(&part, &runner).unwrap();
                tokio::time::sleep(PART_CLAIM_WAIT * 2).await;
            }
        });

        let started = tokio::time::Instant::now();
        let (_claim, renamed) =
            claim_or_rename(dir_path, "handover.bin", &part, &none, true, &cancel)
                .await
                .unwrap();
        assert_eq!(renamed.unwrap().filename, "handover.1.bin");
        assert!(started.elapsed() < PART_CLAIM_WAIT);
        handover.abort();
    }

    #[test]
    fn soulseek_tasks_hold_their_hashed_part_file_by_status() {
        let uri = "slsk://alice/Music/Album/01.flac?size=1024";
        let part = super::super::slsk::partial_path_for_uri(uri, "/dl").unwrap();
        let part_str = part.to_string_lossy().into_owned();
        let make = |status| DownloadTask {
            gid: "slsk-1".into(),
            kind: TaskKind::Slsk,
            status,
            dir: "/dl".into(),
            uris: vec![uri.into()],
            files: vec![DownloadFile {
                index: "1".into(),
                path: "/dl/custom-name.flac".into(),
                length: "1024".into(),
                completed_length: "512".into(),
                selected: "true".into(),
                uris: Vec::new(),
            }],
            ..Default::default()
        };
        let unrelated = DeletedTasks {
            gids: Vec::new(),
            downloads: vec![DeletedDownload {
                replaces_files: false,
                created_at: 1,
                info_hash: None,
                paths: vec!["/dl/other.bin".into()],
            }],
        };
        let matching = DeletedTasks {
            gids: Vec::new(),
            downloads: vec![DeletedDownload {
                replaces_files: false,
                created_at: 1,
                info_hash: None,
                paths: vec![part_str.clone()],
            }],
        };

        for status in [TaskStatus::Active, TaskStatus::Waiting, TaskStatus::Paused] {
            let claims = PathClaims::new(unrelated.paths_still_used(&[make(status)]));
            assert!(claims.claims(&part), "{status:?}");
        }

        let err_unrelated = PathClaims::new(unrelated.paths_still_used(&[make(TaskStatus::Error)]));
        assert!(!err_unrelated.claims(&part));
        let err_matching = PathClaims::new(matching.paths_still_used(&[make(TaskStatus::Error)]));
        assert!(err_matching.claims(&part));

        for status in [TaskStatus::Complete, TaskStatus::Removed] {
            let claims = PathClaims::new(matching.paths_still_used(&[make(status)]));
            assert!(!claims.claims(&part), "{status:?}");
        }
    }
}
