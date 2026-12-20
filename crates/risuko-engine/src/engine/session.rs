use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

use risuko_util::flush::FailedFlush;
use serde_json::Value;

use super::task::{DownloadTask, TaskKind, TaskStatus};

pub const SESSION_FILENAME: &str = "engine-session.json";

#[derive(Serialize, Deserialize)]
pub struct SessionData {
    pub version: u32,
    pub tasks: Vec<DownloadTask>,
}

#[derive(Deserialize)]
struct RawSessionData {
    tasks: Vec<serde_json::Value>,
}

pub enum SaveError {
    Unflushed,
    Failed(String),
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unflushed => f.write_str("Failed to flush finished downloads"),
            Self::Failed(error) => f.write_str(error),
        }
    }
}

pub struct SessionManager {
    path: PathBuf,
    last_hash: Mutex<Option<u64>>,
    blocked: AtomicBool,
    lost_flushes: AtomicU64,
    written_after: AtomicU64,
    pub(crate) written: tokio::sync::Notify,
    #[cfg(test)]
    pub(crate) failing_flushes: Mutex<Vec<FailedFlush>>,
    #[cfg(test)]
    pub(crate) flush_owed: AtomicBool,
}

impl SessionManager {
    pub fn new(config_dir: &Path) -> Self {
        let path = config_dir.join(SESSION_FILENAME);
        Self {
            path,
            last_hash: Mutex::new(None),
            blocked: AtomicBool::new(false),
            lost_flushes: AtomicU64::new(0),
            written_after: AtomicU64::new(0),
            written: tokio::sync::Notify::new(),
            #[cfg(test)]
            failing_flushes: Mutex::new(Vec::new()),
            #[cfg(test)]
            flush_owed: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    pub fn load(&self) -> Vec<DownloadTask> {
        self.load_with_clean_flag().0
    }

    pub fn load_with_clean_flag(&self) -> (Vec<DownloadTask>, bool) {
        let data = match fs::read_to_string(&self.path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Vec::new(), true),
            Err(e) => {
                tracing::warn!("Failed to read engine session: {e}");
                self.set_aside();
                return (Vec::new(), false);
            }
        };

        let mut clean = true;
        let tasks: Vec<DownloadTask> = match serde_json::from_str::<SessionData>(&data) {
            Ok(session) => session.tasks,
            Err(_) => {
                clean = false;
                let entries = match serde_json::from_str::<RawSessionData>(&data) {
                    Ok(session) => session.tasks,
                    Err(e) => {
                        tracing::warn!("Failed to parse engine session: {e}");
                        self.keep_backup();
                        return (Vec::new(), false);
                    }
                };

                let total = entries.len();
                let salvaged: Vec<DownloadTask> = entries
                    .into_iter()
                    .filter_map(|entry| match serde_json::from_value(entry) {
                        Ok(task) => Some(task),
                        Err(e) => {
                            tracing::warn!("Skipping unreadable session task: {e}");
                            None
                        }
                    })
                    .collect();
                if salvaged.len() != total {
                    self.keep_backup();
                }
                salvaged
            }
        };

        let mut normalized = Vec::with_capacity(tasks.len());
        for mut t in tasks {
            if matches!(t.status, TaskStatus::Removed) {
                clean = false;
                continue;
            }
            as_loaded(&mut t);
            if t.status == TaskStatus::Active {
                t.status = TaskStatus::Paused;
                clean = false;
            }
            if super::options::strip_grants(&mut t.options) {
                clean = false;
            }
            if t.download_speed != 0
                || t.upload_speed != 0
                || t.connections != 0
                || t.seeding_since != 0
            {
                t.download_speed = 0;
                t.upload_speed = 0;
                t.connections = 0;
                t.seeding_since = 0;
                clean = false;
            }
            normalized.push(t);
        }
        if clean {
            let mut hasher = DefaultHasher::new();
            data.as_bytes().hash(&mut hasher);
            if let Ok(mut guard) = self.last_hash.lock() {
                *guard = Some(hasher.finish());
            }
        }
        (normalized, clean)
    }

    fn keep_backup(&self) {
        let mut backup = self.path.clone().into_os_string();
        backup.push(".bak");
        if let Err(e) = fs::copy(&self.path, &backup) {
            tracing::warn!("Failed to back up engine session: {e}");
        }
    }

    fn set_aside(&self) {
        let secs = risuko_util::now_secs();
        let mut aside = self.path.clone().into_os_string();
        aside.push(format!(".unreadable-{secs}"));
        let aside = PathBuf::from(aside);
        match fs::rename(&self.path, &aside) {
            Ok(()) => tracing::warn!("Moved unreadable engine session to {}", aside.display()),
            Err(e) => {
                tracing::warn!("Failed to move unreadable engine session aside: {e}");
                self.blocked.store(true, Ordering::Relaxed);
            }
        }
    }

    #[cfg(test)]
    pub fn encode(tasks: &[DownloadTask]) -> Result<Vec<u8>, String> {
        Self::encode_owing(tasks, &|_| false)
    }

    // The same, with the lists that still wait for a flush saved like the ones whose flush was lost
    pub(crate) fn encode_owing(
        tasks: &[DownloadTask],
        owes: &dyn Fn(&DownloadTask) -> bool,
    ) -> Result<Vec<u8>, String> {
        struct Persisted<'a>(&'a [DownloadTask], &'a dyn Fn(&DownloadTask) -> bool);
        impl Serialize for Persisted<'_> {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.collect_seq(
                    self.0
                        .iter()
                        .filter(|t| !matches!(t.status, TaskStatus::Removed))
                        .map(|task| as_saved(task, (self.1)(task))),
                )
            }
        }
        #[derive(Serialize)]
        struct Out<'a> {
            version: u32,
            tasks: Persisted<'a>,
        }
        serde_json::to_vec(&Out {
            version: 1,
            tasks: Persisted(tasks, owes),
        })
        .map_err(|e| e.to_string())
    }

    // A download that finished on another volume is on the disk before the session calls it done
    pub fn write(&self, data: &[u8], finished: &HashSet<String>) -> Result<(), SaveError> {
        if self.blocked.load(Ordering::Relaxed) {
            return Err(SaveError::Failed(
                "engine session was unreadable at startup and could not be moved aside; not overwriting it"
                    .to_string(),
            ));
        }
        let new_hash = {
            let mut hasher = DefaultHasher::new();
            data.hash(&mut hasher);
            hasher.finish()
        };
        // Counted before the write, so a save whose own flush is found lost meanwhile does not pass for the one that followed it
        let lost = self.lost_flushes.load(Ordering::Relaxed);
        // Held for the whole write so a save cut loose at shutdown cannot land after the newer one
        let mut last_hash = self
            .last_hash
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *last_hash == Some(new_hash) && self.path.exists() {
            self.written_after.store(lost, Ordering::Relaxed);
            return Ok(());
        }

        risuko_util::flush::settle_other_devices(&self.path);
        let unflushed = self.unflushed();
        if unflushed.iter().any(|lost| finished.contains(&lost.owner)) {
            return Err(SaveError::Unflushed);
        }
        let owner = self.flush_owner();
        if let Err(e) = crate::traits::write_file_in_order_for(&self.path, data, &owner) {
            // The file may have been replaced before the error, so nothing is known of what is on the disk
            *last_hash = None;
            return Err(SaveError::Failed(format!("Failed to write session: {e}")));
        }

        *last_hash = Some(new_hash);
        self.written_after.store(lost, Ordering::Relaxed);
        // Whoever wrote it, the flush it asked for can fail later with nobody else awake to find out
        self.written.notify_one();
        Ok(())
    }

    pub(crate) fn owes_a_save(&self) -> bool {
        self.written_after.load(Ordering::Relaxed) != self.lost_flushes.load(Ordering::Relaxed)
    }

    pub(crate) fn flush_owner(&self) -> String {
        format!("session:{}", self.path.display())
    }

    // A save whose flush failed may not be the session on the disk, so the same tasks are written once more
    pub(crate) fn take_lost_flush(&self) -> Option<String> {
        let owner = self.flush_owner();
        let mut failed = self.unflushed().into_iter();
        let lost = failed.find(|flush| flush.owner == owner)?;
        self.forget_unflushed(&[owner]);
        let mut last_hash = self
            .last_hash
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *last_hash = None;
        self.lost_flushes.fetch_add(1, Ordering::Relaxed);
        Some(lost.error)
    }

    // The flush a save shares with other files can fail on their account, so the last save goes through its own file
    pub(crate) fn flush(&self) -> std::io::Result<()> {
        if !cfg!(target_os = "macos") {
            return Ok(());
        }
        match fs::File::open(&self.path) {
            Ok(file) => risuko_util::flush::sync_all(&file)?,
            Err(gone) if gone.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(other) => return Err(other),
        }
        risuko_util::flush::try_sync_parent(&self.path)
    }

    #[cfg(not(test))]
    pub(crate) fn unflushed(&self) -> Vec<FailedFlush> {
        risuko_util::flush::failed()
    }

    #[cfg(test)]
    pub(crate) fn unflushed(&self) -> Vec<FailedFlush> {
        let mut found = risuko_util::flush::failed();
        let forced = self
            .failing_flushes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        found.extend(forced.iter().cloned());
        found
    }

    #[cfg(not(test))]
    pub(crate) fn owes_flush(&self) -> bool {
        risuko_util::flush::owed()
    }

    #[cfg(test)]
    pub(crate) fn owes_flush(&self) -> bool {
        self.flush_owed.load(Ordering::Relaxed)
    }

    pub(crate) fn forget_unflushed(&self, owners: &[String]) {
        risuko_util::flush::forget_failed(owners);
        #[cfg(test)]
        self.failing_flushes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|failed| !owners.contains(&failed.owner));
    }

    #[cfg(test)]
    pub fn save(&self, tasks: &[DownloadTask]) -> Result<(), String> {
        self.write(&Self::encode(tasks)?, &HashSet::new())
            .map_err(|e| e.to_string())
    }
}

const STAGED: &str = ".part";
const STAGING_NAMES_TRIED: u32 = 1000;

// A name nothing has, where an engine that stages a file named .part in the file itself begins a fetch of its own
fn unused_staging_name(path: &str) -> Option<String> {
    let stem = path.strip_suffix(STAGED)?;
    let numbered = (1..=STAGING_NAMES_TRIED).map(|n| format!("{stem}.{n}{STAGED}{STAGED}"));
    let mut names = std::iter::once(format!("{path}{STAGED}")).chain(numbered);
    // A link that leads nowhere has its name as well, and a fetch would write where it leads
    names.find(|name| {
        let found = std::fs::symlink_metadata(name);
        matches!(found, Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    })
}

// An engine from before the flag skips a file its counters call finished, so a list that owes a flush is saved with those as not fetched
fn as_saved(task: &DownloadTask, owes: bool) -> std::borrow::Cow<'_, DownloadTask> {
    if task.kind != TaskKind::Metalink || !(task.unflushed || owes) {
        return std::borrow::Cow::Borrowed(task);
    }
    let mut saved = task.clone();
    saved.unflushed = true;
    for (at, file) in saved.files.iter_mut().enumerate() {
        let len: u64 = file.length.parse().unwrap_or(0);
        let counted: u64 = file.completed_length.parse().unwrap_or(0);
        if len == 0 || counted < len {
            continue;
        }
        // Such an engine stages a fetch in the file itself when its name ends in .part, so that one is saved under a name nothing has. What takes that name after the save is not seen
        let named_staged = file.path.ends_with(STAGED);
        let staged = unused_staging_name(&file.path).filter(|_| named_staged);
        // With no such name the file stays counted, as a fetch of it would begin by emptying it
        if named_staged && staged.is_none() {
            continue;
        }
        if file.selected != "false" {
            saved.completed_length = saved.completed_length.saturating_sub(counted);
        }
        file.completed_length = "0".to_string();
        if let Some(staged) = staged {
            let was = std::mem::replace(&mut file.path, staged);
            saved.unflushed_paths.insert(at, was);
        }
        saved.unflushed_files.push(at);
    }
    if !saved.unflushed_files.is_empty() {
        // Such an engine also fetches over whatever has the name of a file when told not to rename, so the saved list tells it to
        let renaming = "auto-file-renaming".to_string();
        let was = saved.options.insert(renaming.clone(), Value::Bool(true));
        // None stands for an option that was not set, which is not the same as one set to null
        let was = was.into_iter().collect();
        saved.unflushed_options.insert(renaming, was);
    }
    std::borrow::Cow::Owned(saved)
}

// This engine knows which files those were, and counts them again
fn as_loaded(task: &mut DownloadTask) {
    for (name, mut was) in std::mem::take(&mut task.unflushed_options) {
        match was.pop() {
            Some(was) => task.options.insert(name, was),
            None => task.options.remove(&name),
        };
    }
    let mut paths = std::mem::take(&mut task.unflushed_paths);
    for at in std::mem::take(&mut task.unflushed_files) {
        let Some(file) = task.files.get_mut(at).filter(|_| task.unflushed) else {
            continue;
        };
        let len: u64 = file.length.parse().unwrap_or(0);
        if file.completed_length.parse::<u64>().unwrap_or(0) != 0 {
            continue;
        }
        file.completed_length = len.to_string();
        if file.selected != "false" {
            task.completed_length = task.completed_length.saturating_add(len);
        }
        if let Some(was) = paths.remove(&at) {
            file.path = was;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Map;
    use tempfile::TempDir;

    fn make_http_task(gid: &str, status: TaskStatus) -> DownloadTask {
        let mut task = DownloadTask::new_http(
            gid.into(),
            vec!["http://example.com/file.zip".into()],
            "/dl".into(),
            None,
            Map::new(),
        );
        task.status = status;
        task
    }

    #[test]
    fn load_stops_the_seed_clock_and_keeps_the_time_already_seeded() {
        let dir = TempDir::new().unwrap();
        let mgr = SessionManager::new(dir.path());
        let mut task = make_http_task("gid1", TaskStatus::Active);
        task.seeder = true;
        task.seeding_since = 1;
        task.seeded_ms = 5000;
        mgr.save(&[task.clone()]).unwrap();
        let loaded = mgr.load();
        assert_eq!(loaded[0].status, TaskStatus::Paused);
        assert_eq!((loaded[0].seeded_ms, loaded[0].seeding_since), (5000, 0));

        let mut old = serde_json::to_value(&task).unwrap();
        old.as_object_mut().unwrap().remove("seeded_ms");
        let file = serde_json::json!({ "version": 1, "tasks": [old] });
        fs::write(dir.path().join(SESSION_FILENAME), file.to_string()).unwrap();
        let loaded = mgr.load();
        assert_eq!((loaded[0].seeded_ms, loaded[0].seeding_since), (0, 0));
        assert!(loaded[0].seeder);
    }

    #[test]
    fn load_drops_grants_a_caller_saved_among_the_options() {
        let dir = TempDir::new().unwrap();
        let mgr = SessionManager::new(dir.path());
        let mut task = make_http_task("gid1", TaskStatus::Paused);
        let owned = serde_json::json!({"root": "/dl", "files": [[0, 9]]});
        task.options.insert("risuko-owned-files".into(), owned);
        task.options.insert("risuko-resumed".into(), true.into());
        task.options.insert("split".into(), 4.into());
        mgr.save(&[task]).unwrap();
        let (loaded, clean) = mgr.load_with_clean_flag();
        let kept: Vec<&String> = loaded[0].options.keys().collect();
        assert_eq!(kept, ["split"]);
        assert!(!clean, "the cleaned list has to be saved again");
    }

    #[test]
    fn save_leaves_no_temp_files() {
        let dir = TempDir::new().unwrap();
        let mgr = SessionManager::new(dir.path());
        mgr.save(&[make_http_task("gid1", TaskStatus::Active)])
            .unwrap();
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = TempDir::new().unwrap();
        let mgr = SessionManager::new(dir.path());

        let tasks = vec![
            make_http_task("gid1", TaskStatus::Paused),
            make_http_task("gid2", TaskStatus::Complete),
        ];

        mgr.save(&tasks).unwrap();
        let loaded = mgr.load();

        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].gid, "gid1");
        assert_eq!(loaded[0].status, TaskStatus::Paused);
        assert_eq!(loaded[1].gid, "gid2");
        assert_eq!(loaded[1].status, TaskStatus::Complete);
    }

    #[test]
    fn load_missing_file_returns_empty() {
        let dir = TempDir::new().unwrap();
        let mgr = SessionManager::new(dir.path());
        assert!(mgr.load().is_empty());
    }

    #[test]
    fn load_corrupt_json_returns_empty() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(SESSION_FILENAME);
        fs::write(&path, "not valid json {{{").unwrap();

        let mgr = SessionManager::new(dir.path());
        assert!(mgr.load().is_empty());
        assert_eq!(
            fs::read_to_string(dir.path().join("engine-session.json.bak")).unwrap(),
            "not valid json {{{"
        );
    }

    #[test]
    fn load_keeps_readable_tasks_next_to_an_unreadable_one() {
        let dir = TempDir::new().unwrap();
        let mgr = SessionManager::new(dir.path());
        mgr.save(&[
            make_http_task("first", TaskStatus::Paused),
            make_http_task("second", TaskStatus::Waiting),
        ])
        .unwrap();

        let path = dir.path().join(SESSION_FILENAME);
        let mut session: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        session["tasks"][0]["status"] = serde_json::json!("from-a-newer-build");
        fs::write(&path, serde_json::to_string(&session).unwrap()).unwrap();

        let loaded = mgr.load();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].gid, "second");
        assert!(dir.path().join("engine-session.json.bak").exists());
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_session_is_moved_aside_not_overwritten() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let path = dir.path().join(SESSION_FILENAME);
        SessionManager::new(dir.path())
            .save(&[make_http_task("first", TaskStatus::Paused)])
            .unwrap();
        let original_len = fs::metadata(&path).unwrap().len();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read_to_string(&path).is_ok() {
            return;
        }

        let mgr = SessionManager::new(dir.path());
        assert!(mgr.load().is_empty());

        let set_aside = |dir: &Path| -> Vec<PathBuf> {
            fs::read_dir(dir)
                .unwrap()
                .flatten()
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with("engine-session.json.unreadable-")
                })
                .map(|e| e.path())
                .collect()
        };
        let moved = set_aside(dir.path());
        assert_eq!(moved.len(), 1);
        assert_eq!(fs::metadata(&moved[0]).unwrap().len(), original_len);
        assert!(!path.exists());

        mgr.save(&[make_http_task("second", TaskStatus::Waiting)])
            .unwrap();
        assert!(path.exists());
        assert_eq!(set_aside(dir.path()), moved);
    }

    #[test]
    fn active_tasks_become_paused_on_load() {
        let dir = TempDir::new().unwrap();
        let mgr = SessionManager::new(dir.path());

        let mut task = make_http_task("gid1", TaskStatus::Active);
        task.download_speed = 1000;
        task.connections = 5;

        mgr.save(&[task]).unwrap();
        let loaded = mgr.load();

        assert_eq!(loaded[0].status, TaskStatus::Paused);
        assert_eq!(loaded[0].download_speed, 0);
        assert_eq!(loaded[0].connections, 0);
    }

    #[test]
    fn removed_tasks_filtered_on_save_and_load() {
        let dir = TempDir::new().unwrap();
        let mgr = SessionManager::new(dir.path());

        let tasks = vec![
            make_http_task("kept", TaskStatus::Paused),
            make_http_task("gone", TaskStatus::Removed),
        ];

        mgr.save(&tasks).unwrap();
        let loaded = mgr.load();

        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].gid, "kept");
    }

    #[test]
    fn encode_skips_removed_tasks_and_runtime_peers() {
        let mut live = make_http_task("live", TaskStatus::Active);
        live.peers.push(crate::engine::task::PeerInfo {
            ip: "1.2.3.4".into(),
            port: "1".into(),
            percent: 0,
            am_choking: "true".into(),
            peer_choking: "true".into(),
            seeder: "false".into(),
            peer_id: String::new(),
            peer_client_name: String::new(),
            am_interested: String::new(),
            peer_interested: String::new(),
            download_speed: 0,
            upload_speed: 0,
            downloaded: 0,
            uploaded: 0,
            progress: 0.0,
            incoming: false,
            snubbed: false,
            handshaking: false,
            optimistic_unchoke: false,
            bitfield: String::new(),
            raw_bitfield: std::sync::Arc::from([0xffu8].as_slice()),
        });
        let tasks = vec![live, make_http_task("gone", TaskStatus::Removed)];
        let bytes = SessionManager::encode(&tasks).unwrap();
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(!text.contains("gone"));
        assert!(!text.contains("1.2.3.4"));
        let parsed: SessionData = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed.tasks.len(), 1);
    }

    #[test]
    fn a_save_that_failed_is_not_taken_for_what_is_on_the_disk() {
        let dir = TempDir::new().unwrap();
        let mgr = SessionManager::new(dir.path());
        let none = HashSet::new();
        let save = |data: &[u8]| mgr.write(data, &none).map_err(|e| e.to_string());
        save(b"first").unwrap();

        fs::remove_file(&mgr.path).unwrap();
        fs::create_dir(&mgr.path).unwrap();
        fs::write(mgr.path.join("held"), b"").unwrap();
        assert!(save(b"second").is_err(), "a folder is in its place");
        fs::remove_dir_all(&mgr.path).unwrap();
        fs::write(&mgr.path, b"second").unwrap();

        save(b"first").unwrap();
        assert_eq!(fs::read(&mgr.path).unwrap(), b"first");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_last_flush_tells_of_a_folder_that_cannot_be_flushed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        let folder = dir.path().join("kept");
        fs::create_dir(&folder).unwrap();
        let mgr = SessionManager::new(&folder);
        assert!(mgr.flush().is_ok(), "no session yet");
        assert!(mgr.write(b"saved", &HashSet::new()).is_ok());
        assert!(mgr.flush().is_ok());

        fs::set_permissions(&folder, fs::Permissions::from_mode(0o300)).unwrap();
        let (opened, shut) = (fs::File::open(&folder), mgr.flush());
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
        // Whoever may open any folder has nothing to be told
        if opened.is_err() {
            assert!(shut.is_err(), "the folder could not be opened");
        }
    }

    #[test]
    fn a_list_that_still_waits_for_a_flush_is_saved_as_one_whose_flush_was_lost() {
        let file = |done: u64| crate::engine::task::DownloadFile {
            index: "1".to_string(),
            path: "/dl/1.bin".to_string(),
            length: "3".to_string(),
            completed_length: done.to_string(),
            selected: "true".to_string(),
            uris: Vec::new(),
        };
        let files = vec![file(3), file(1)];
        let at = "/dl".to_string();
        let mut list = DownloadTask::new_metalink("gm".into(), at, None, Map::new(), files);
        list.status = TaskStatus::Active;
        list.completed_length = 4;
        let plain = make_http_task("gh", TaskStatus::Active);
        let tasks = [list, plain];

        let saved = |owes: bool| -> (Vec<DownloadTask>, serde_json::Value) {
            let dir = TempDir::new().unwrap();
            let mgr = SessionManager::new(dir.path());
            let bytes = SessionManager::encode_owing(&tasks, &|_| owes).unwrap();
            mgr.write(&bytes, &HashSet::new())
                .map_err(|e| e.to_string())
                .unwrap();
            let loaded = mgr.load_with_clean_flag().0;
            (loaded, serde_json::from_slice(&bytes).unwrap())
        };
        let (settled, written) = saved(false);
        assert!(!settled[0].unflushed);
        assert_eq!(written["tasks"][0]["files"][0]["completedLength"], "3");

        let (waiting, written) = saved(true);
        let older_reads = &written["tasks"][0]["files"];
        assert_eq!(
            older_reads[0]["completedLength"], "0",
            "an older engine fetches it"
        );
        assert_eq!(older_reads[1]["completedLength"], "1");
        assert!(waiting[0].unflushed, "its whole files are flushed again");
        assert_eq!(
            waiting[0].files[0].completed_length, "3",
            "this engine knows"
        );
        assert_eq!(waiting[0].completed_length, 4);
        assert!(
            !waiting[1].unflushed,
            "a single file is fetched again as it is"
        );
    }
}
