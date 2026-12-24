use std::cell::LazyCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::join_all;
use risuko_bt::core::Id32;
use risuko_bt::storage::{parts_dir_for, FileInfo, FileSet};
use risuko_bt::TorrentMeta;
use tokio::sync::{Mutex, OwnedMutexGuard, Semaphore};

use super::manager::{saved_torrent_path_in, RevLock};
use super::part_claim::{fold_component, lexically_normalize, normalized_path_key};
use super::task::{DownloadTask, TaskKind, TaskStatus};
use super::torrent::TorrentEngine;

pub(crate) const PATH_CONFLICT: &str =
    "Another torrent in the list already uses this path for a different file";
pub(crate) const ALREADY_REGISTERED: &str = "is already registered by task";
const DISK_ANSWER_LIMIT: Duration = Duration::from_secs(5);
const MAX_LOOKUPS_PER_CALL: usize = 8;
const MAX_LOOKUPS_PER_ROOT: usize = 4;
// For all adds together, since a lookup on a drive that is gone keeps its thread until the drive answers
static FOLDER_LOOKUPS: Semaphore = Semaphore::const_new(32);

struct ListedTorrent {
    info_hash: String,
    finished: bool,
    selected: HashSet<usize>,
    files: Vec<ListedFile>,
}

struct ListedFile {
    position: usize,
    path: PathBuf,
    length: u64,
}

struct Selection {
    files: HashSet<usize>,
    pieces: HashSet<u64>,
}

struct Layout {
    meta: Arc<TorrentMeta>,
    files: FileSet,
    selectable: Vec<usize>,
    roots: HashMap<Vec<String>, Id32>,
}

impl Layout {
    fn new(meta: Arc<TorrentMeta>, root: &Path) -> Self {
        Self {
            files: FileSet::from_meta(&meta.info, root),
            selectable: meta.info.selectable_file_indices(),
            roots: meta
                .info_v2
                .iter()
                .flat_map(|v2| &v2.files)
                .map(|file| (file.path.clone(), file.pieces_root))
                .collect(),
            meta,
        }
    }

    fn file(&self, index: usize) -> &FileInfo {
        &self.files.files()[index]
    }

    fn outer_pieces(&self, index: usize) -> [u64; 2] {
        let piece = u64::from(self.meta.info.piece_length);
        let file = self.file(index);
        let last = file.offset + file.length.max(1) - 1;
        [file.offset / piece, last / piece]
    }

    fn select(&self, files: impl Iterator<Item = usize>) -> Selection {
        let files: HashSet<usize> = files.collect();
        let filled = files.iter().filter(|&&index| self.file(index).length > 0);
        Selection {
            pieces: filled.flat_map(|&index| self.outer_pieces(index)).collect(),
            files,
        }
    }

    fn may_write(&self, index: usize, selection: &Selection, root: &Path) -> bool {
        if selection.files.contains(&index) {
            return true;
        }
        let shares_a_piece = || {
            let pieces = self.outer_pieces(index);
            pieces.iter().any(|piece| selection.pieces.contains(piece))
        };
        // The end of a neighbour's piece stays in the part file once there is one
        let has_part = || {
            let parts = parts_dir_for(root, &self.meta.info_hash.to_hex());
            parts.join(index.to_string()).exists()
        };
        self.file(index).length > 0 && shares_a_piece() && !has_part()
    }

    fn whole_piece(&self, file: &FileInfo, at: u64) -> Option<(u64, &[u8])> {
        let piece = u64::from(self.meta.info.piece_length);
        let start = file.offset + at;
        let len = piece.min(self.files.total_length() - start);
        if !start.is_multiple_of(piece) || at + len > file.length {
            return None;
        }
        let index = usize::try_from(start / piece).ok()?;
        let hash = self.meta.info.pieces.as_chunks::<20>().0.get(index)?;
        Some((len, hash))
    }

    fn may_hold_the_same(&self, index: usize, other: &Self, other_index: usize) -> bool {
        let (mine, theirs) = (self.file(index), other.file(other_index));
        if mine.length != theirs.length {
            return false;
        }
        let root = |layout: &Self, index: usize| {
            let path = &layout.meta.info.files[index].path;
            layout.roots.get(path).copied()
        };
        if let (Some(mine), Some(theirs)) = (root(self, index), root(other, other_index)) {
            return mine == theirs;
        }
        let piece = u64::from(self.meta.info.piece_length);
        let first = mine.offset.next_multiple_of(piece) - mine.offset;
        (first..mine.length)
            .step_by(self.meta.info.piece_length as usize)
            .all(
                |at| match (self.whole_piece(mine, at), other.whole_piece(theirs, at)) {
                    (Some((len, hash)), Some((other_len, other_hash))) => {
                        len != other_len || hash == other_hash
                    }
                    _ => true,
                },
            )
    }
}

fn file_names<'a>(paths: impl Iterator<Item = &'a Path>) -> HashSet<OsString> {
    paths
        .filter_map(Path::file_name)
        .map(fold_component)
        .collect()
}

fn torrents_with_a_name_of(
    files: &FileSet,
    info_hash: &str,
    tasks: &[DownloadTask],
    gid: &str,
) -> Vec<ListedTorrent> {
    let real = files.files().iter().filter(|file| !file.padding);
    let names = file_names(real.map(|file| file.path.as_path()));
    let mut found = Vec::new();
    for task in tasks {
        let Some(other) = task.info_hash.as_deref() else {
            continue;
        };
        if task.kind != TaskKind::Torrent
            || task.status == TaskStatus::Removed
            || task.gid == gid
            || other.eq_ignore_ascii_case(info_hash)
        {
            continue;
        }
        let files: Vec<ListedFile> = (task.files.iter().enumerate())
            .filter_map(|(position, file)| {
                let path = Path::new(&file.path);
                let known = names.contains(&fold_component(path.file_name()?));
                known.then_some(())?;
                Some(ListedFile {
                    position,
                    path: path.to_path_buf(),
                    length: file.length.parse().ok()?,
                })
            })
            .collect();
        if files.is_empty() {
            continue;
        }
        let selected = (task.files.iter().enumerate())
            .filter(|(_, file)| file.selected == "true")
            .map(|(position, _)| position)
            .collect();
        found.push(ListedTorrent {
            info_hash: other.to_string(),
            finished: task.status == TaskStatus::Complete,
            selected,
            files,
        });
    }
    found
}

fn root_above(path: &Path, inside: &Path) -> Option<PathBuf> {
    let depth = inside.components().count();
    path.ancestors().nth(depth).map(Path::to_path_buf)
}

fn taken_path(
    new: &Layout,
    selected: Option<&HashSet<usize>>,
    listed: &[ListedTorrent],
    folders: &HashMap<PathBuf, PathBuf>,
    load: impl Fn(&str) -> Option<Arc<TorrentMeta>>,
) -> Option<PathBuf> {
    let key = |path: &Path| {
        let folder = folders.get(path.parent()?)?;
        Some(folder.join(fold_component(path.file_name()?)))
    };
    let wanted = |index: &usize| selected.is_none_or(|set| set.contains(index));
    let selection = new.select(new.selectable.iter().copied().filter(wanted));
    let mine: HashMap<PathBuf, usize> = (new.selectable.iter())
        .filter_map(|&index| Some((key(&new.file(index).path)?, index)))
        .filter(|&(_, index)| new.may_write(index, &selection, new.files.root()))
        .collect();
    listed.iter().find_map(|torrent| {
        let other = LazyCell::new(|| {
            let layout = Layout::new(load(&torrent.info_hash)?, Path::new(""));
            let selected = (torrent.selected.iter())
                .filter_map(|&position| layout.selectable.get(position).copied());
            let selection = layout.select(selected);
            Some((layout, selection))
        });
        torrent.files.iter().find_map(|file| {
            let index = *mine.get(&key(&file.path)?)?;
            let own = new.file(index);
            let theirs = || {
                let (layout, selection) = other.as_ref()?;
                let index = *layout.selectable.get(file.position)?;
                Some((layout, selection, index))
            };
            let is_written = torrent.selected.contains(&file.position)
                || match theirs() {
                    Some((layout, selection, index)) => {
                        root_above(&file.path, &layout.file(index).path)
                            .is_some_and(|root| layout.may_write(index, selection, &root))
                    }
                    None => !torrent.finished,
                };
            let may_be_same = || {
                theirs()
                    .is_some_and(|(layout, _, theirs)| new.may_hold_the_same(index, layout, theirs))
            };
            let same = own.length == file.length && (own.length == 0 || may_be_same());
            let conflict = is_written && !same && !(torrent.finished && !file.path.exists());
            conflict.then(|| own.path.clone())
        })
    })
}

fn lookup_root_key(folder: &Path) -> PathBuf {
    let normalized = lexically_normalize(folder);
    let mut comps = normalized.components();
    let mut out = PathBuf::new();
    match comps.next() {
        Some(std::path::Component::Prefix(prefix)) => {
            out.push(prefix.as_os_str());
            if let Some(root @ std::path::Component::RootDir) = comps.next() {
                out.push(root.as_os_str());
            }
        }
        Some(std::path::Component::RootDir) => {
            out.push(std::path::Component::RootDir.as_os_str());
            if let Some(first) = comps.next() {
                let first_str = first.as_os_str().to_string_lossy();
                out.push(first.as_os_str());
                if matches!(first_str.as_ref(), "volumes" | "Volumes" | "mnt" | "media") {
                    if let Some(second) = comps.next() {
                        out.push(second.as_os_str());
                    }
                }
            }
        }
        Some(other) => out.push(other.as_os_str()),
        None => {}
    }
    out
}

// A folder that does not answer, on a network drive that is gone, is only compared by its name
async fn folder_keys(
    folders: HashSet<PathBuf>,
    limit: Duration,
    lookups: &'static Semaphore,
    key: impl Fn(&Path) -> PathBuf + Copy + Send + 'static,
) -> HashMap<PathBuf, PathBuf> {
    let deadline = tokio::time::Instant::now() + limit;
    let per_call = Arc::new(Semaphore::new(MAX_LOOKUPS_PER_CALL));
    let mut per_root: HashMap<PathBuf, Arc<Semaphore>> = HashMap::new();
    let keys = folders.into_iter().map(|folder| {
        let root_gate = per_root
            .entry(lookup_root_key(&folder))
            .or_insert_with(|| Arc::new(Semaphore::new(MAX_LOOKUPS_PER_ROOT)))
            .clone();
        let call_gate = per_call.clone();
        async move {
            let asked = folder.clone();
            let lookup = async move {
                let root_permit = root_gate.acquire_owned().await.ok()?;
                let call_permit = call_gate.acquire_owned().await.ok()?;
                let permit = lookups.acquire().await.ok()?;
                let answer = tokio::task::spawn_blocking(move || {
                    let (_root, _call, _global) = (root_permit, call_permit, permit);
                    key(&asked)
                });
                answer.await.ok()
            };
            let answer = tokio::time::timeout_at(deadline, lookup).await;
            let key = answer.ok().flatten();
            let key = key.unwrap_or_else(|| lexically_normalize(&folder));
            (folder, key)
        }
    });
    join_all(keys).await.into_iter().collect()
}

// The engine does not know a torrent whose check still waits for the drive
pub(crate) fn is_being_checked(task: &DownloadTask, updating: &HashSet<String>) -> bool {
    task.status != TaskStatus::Removed && updating.contains(&task.gid)
}

pub(crate) struct NewTorrentPaths {
    tasks: Arc<RevLock>,
    updating_tasks: Arc<risuko_util::sync::Mutex<HashSet<String>>>,
    config_dir: PathBuf,
    gid: String,
    pub(super) checks_files: bool,
    adds: Arc<Mutex<()>>,
    held: Option<OwnedMutexGuard<()>>,
}

impl NewTorrentPaths {
    pub(super) fn new(
        tasks: Arc<RevLock>,
        updating_tasks: Arc<risuko_util::sync::Mutex<HashSet<String>>>,
        config_dir: PathBuf,
        gid: String,
        adds: Arc<Mutex<()>>,
    ) -> Self {
        Self {
            tasks,
            updating_tasks,
            config_dir,
            gid,
            checks_files: true,
            adds,
            held: None,
        }
    }

    // Kept until the new torrent is in the list, or two at once would both pass
    pub(crate) async fn hold(&mut self) {
        if self.held.is_none() {
            self.held = Some(self.adds.clone().lock_owned().await);
        }
    }

    pub(crate) async fn check(
        &mut self,
        engine: &TorrentEngine,
        meta: &TorrentMeta,
        root: &Path,
        only_files: Option<&[usize]>,
    ) -> Result<(), String> {
        self.hold().await;
        let info_hash = meta.info_hash.to_hex();
        let files = FileSet::from_meta(&meta.info, root);
        let listed = {
            let tasks = self.tasks.read().await;
            if let Some(owner) = self.other_checked_task(&tasks, &info_hash) {
                return Err(format!("InfoHash {info_hash} {ALREADY_REGISTERED} {owner}"));
            }
            if !self.checks_files {
                return Ok(());
            }
            torrents_with_a_name_of(&files, &info_hash, &tasks, &self.gid)
        };
        if listed.is_empty() {
            return Ok(());
        }
        let listed_paths = || {
            let files = listed.iter().flat_map(|torrent| &torrent.files);
            files.map(|file| file.path.as_path())
        };
        let names = file_names(listed_paths());
        let is_listed = |path: &&Path| {
            let name = path.file_name().map(fold_component);
            name.is_some_and(|name| names.contains(&name))
        };
        let own_paths = files.files().iter().map(|file| file.path.as_path());
        let folders = own_paths
            .filter(is_listed)
            .chain(listed_paths())
            .filter_map(|path| path.parent().map(Path::to_path_buf))
            .collect();
        let folders = folder_keys(
            folders,
            DISK_ANSWER_LIMIT,
            &FOLDER_LOOKUPS,
            normalized_path_key,
        )
        .await;

        let new = Layout::new(Arc::new(meta.clone()), root);
        let selected: Option<HashSet<usize>> =
            only_files.map(|files| files.iter().copied().collect());
        let (engine, config_dir) = (engine.clone(), self.config_dir.clone());
        let taken = tokio::task::spawn_blocking(move || {
            taken_path(&new, selected.as_ref(), &listed, &folders, |hash| {
                known_metadata(&engine, &config_dir, hash)
            })
        });
        let taken = tokio::time::timeout(DISK_ANSWER_LIMIT, taken)
            .await
            .map_err(|_| format!("The disk of {} does not answer", root.display()))?
            .map_err(|e| e.to_string())?;
        match taken {
            None => Ok(()),
            Some(path) => Err(format!(
                "{PATH_CONFLICT}: {}. Choose another folder, or remove that torrent from the list first",
                path.display()
            )),
        }
    }

    fn other_checked_task(&self, tasks: &[DownloadTask], info_hash: &str) -> Option<String> {
        let updating = self.updating_tasks.lock();
        let owner = tasks.iter().find(|task| {
            task.gid != self.gid
                && is_being_checked(task, &updating)
                && (task.info_hash.as_deref()).is_some_and(|h| h.eq_ignore_ascii_case(info_hash))
        });
        owner.map(|task| task.gid.clone())
    }

    pub(crate) fn release(&mut self) {
        self.held = None;
    }
}

pub(crate) fn known_metadata(
    engine: &TorrentEngine,
    config_dir: &Path,
    info_hash: &str,
) -> Option<Arc<TorrentMeta>> {
    engine.loaded_metadata(info_hash).or_else(|| {
        let data = std::fs::read(saved_torrent_path_in(config_dir, info_hash)?).ok()?;
        risuko_bt::parse_torrent(&data).ok().map(Arc::new)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use risuko_bt::core::MetaVersion;
    use risuko_bt::create::{create_torrent, CreateOptions};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const PIECE: usize = 16 * 1024;

    fn layout_in(
        root: &Path,
        files: &[(&str, &[u8])],
        version: MetaVersion,
        piece_length: usize,
    ) -> Layout {
        let dir = tempfile::tempdir().unwrap();
        let pack = dir.path().join("pack");
        std::fs::create_dir_all(&pack).unwrap();
        for (name, data) in files {
            std::fs::write(pack.join(name), data).unwrap();
        }
        let options = CreateOptions {
            version,
            piece_length: Some(piece_length as u32),
            ..Default::default()
        };
        let stop = std::sync::atomic::AtomicBool::new(false);
        let created = create_torrent(&pack, &options, |_, _| {}, &stop).unwrap();
        let meta = risuko_bt::parse_torrent(&created.bytes).unwrap();
        Layout::new(Arc::new(meta), root)
    }

    fn layout(files: &[(&str, &[u8])], version: MetaVersion, piece_length: usize) -> Layout {
        layout_in(Path::new("/pack"), files, version, piece_length)
    }

    fn index_of(layout: &Layout, name: &str) -> usize {
        let named = |&&index: &&usize| layout.file(index).path.ends_with(name);
        *layout.selectable.iter().find(named).unwrap()
    }

    fn may_match(a: &Layout, b: &Layout) -> bool {
        a.may_hold_the_same(index_of(a, "x.bin"), b, index_of(b, "x.bin"))
    }

    #[test]
    fn files_of_one_size_differ_when_a_hash_of_both_does() {
        let same = vec![7u8; 40_000];
        let (mut start, mut end) = (same.clone(), same.clone());
        start[0] = 1;
        end[39_999] = 1;
        for version in [MetaVersion::V1, MetaVersion::V2, MetaVersion::Hybrid] {
            let own = layout(&[("x.bin", &same)], version, PIECE);
            for (data, piece_length, expected) in [
                (&same, PIECE, true),
                (&start, PIECE, false),
                (&end, PIECE, false),
                (&same, 2 * PIECE, true),
                (&start, 2 * PIECE, version == MetaVersion::V1),
                (&end, 2 * PIECE, false),
            ] {
                let other = layout(&[("x.bin", data)], version, piece_length);
                assert_eq!(
                    may_match(&own, &other),
                    expected,
                    "{version:?} {piece_length}"
                );
                assert_eq!(may_match(&other, &own), expected);
            }
        }
    }

    #[test]
    fn a_file_at_another_offset_is_compared_where_the_pieces_line_up() {
        let (same, mut changed) = (vec![7u8; 3 * PIECE], vec![7u8; 3 * PIECE]);
        changed[PIECE] = 1;
        let own = layout(&[("x.bin", &same)], MetaVersion::V1, PIECE);
        let before = vec![9u8; 2 * PIECE];
        for (data, before, expected) in [
            (&same, &before[..], true),
            (&changed, &before[..], false),
            (&changed, &before[..100], true),
        ] {
            let files = [("a.bin", before), ("x.bin", &data[..])];
            let other = layout(&files, MetaVersion::V1, PIECE);
            assert_eq!(may_match(&own, &other), expected);
            assert_eq!(may_match(&other, &own), expected);
        }
        let shorter = layout(&[("x.bin", &same[1..])], MetaVersion::V1, PIECE);
        assert!(!may_match(&own, &shorter));
    }

    #[test]
    fn an_unselected_file_counts_while_it_shares_a_piece_and_has_no_part_file() {
        let dir = tempfile::tempdir().unwrap();
        let whole = vec![1u8; PIECE];
        let uneven = vec![1u8; PIECE + 1];
        for (first, has_part, expected) in [
            (&whole, false, &["a.bin"][..]),
            (&uneven, false, &["a.bin", "b.bin"]),
            (&uneven, true, &["a.bin"]),
        ] {
            let files = [("a.bin", &first[..]), ("b.bin", &whole), ("c.bin", &whole)];
            let layout = layout_in(dir.path(), &files, MetaVersion::V1, PIECE);
            let parts = parts_dir_for(dir.path(), &layout.meta.info_hash.to_hex());
            if has_part {
                std::fs::create_dir_all(&parts).unwrap();
                std::fs::write(parts.join(index_of(&layout, "b.bin").to_string()), b"").unwrap();
            }
            let selection = layout.select(std::iter::once(index_of(&layout, "a.bin")));
            let written: Vec<_> = (layout.selectable.iter())
                .filter(|&&index| layout.may_write(index, &selection, dir.path()))
                .map(|&index| layout.file(index).path.file_name().unwrap())
                .collect();
            assert_eq!(written, expected);
        }
    }

    #[tokio::test]
    async fn a_folder_that_does_not_answer_is_compared_by_its_name() {
        static LOOKUPS: Semaphore = Semaphore::const_new(2);
        let folders = ["/dead/./a", "/linked"].map(PathBuf::from);
        let limit = Duration::from_millis(500);
        let keys = folder_keys(folders.into(), limit, &LOOKUPS, |folder| {
            if folder.starts_with("/dead") {
                std::thread::sleep(Duration::from_secs(2));
            }
            Path::new("/real").join(folder.file_name().unwrap())
        });
        let keys = keys.await;
        assert_eq!(keys[Path::new("/dead/./a")], Path::new("/dead/a"));
        assert_eq!(keys[Path::new("/linked")], Path::new("/real/linked"));
    }

    #[tokio::test]
    async fn folders_that_do_not_answer_take_only_a_few_threads() {
        static LOOKUPS: Semaphore = Semaphore::const_new(3);
        static STARTED: AtomicUsize = AtomicUsize::new(0);
        let limit = Duration::from_millis(100);
        for _ in 0..2 {
            let folders = (0..20).map(|n| PathBuf::from(format!("/dead/./{n}")));
            let keys = folder_keys(folders.collect(), limit, &LOOKUPS, |folder| {
                STARTED.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(Duration::from_secs(2));
                folder.to_path_buf()
            });
            let keys = keys.await;
            assert_eq!(keys.len(), 20);
            assert_eq!(keys[Path::new("/dead/./7")], Path::new("/dead/7"));
        }
        tokio::time::sleep(limit).await;
        assert_eq!(STARTED.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn an_empty_file_does_not_replace_a_filled_one() {
        let dir = tempfile::tempdir().unwrap();
        let files: [(&str, &[u8]); 2] = [("x.bin", b""), ("y.bin", b"data")];
        let new = layout_in(dir.path(), &files, MetaVersion::V1, PIECE);
        let path = dir.path().join("x.bin");
        let folders = HashMap::from([(dir.path().to_path_buf(), dir.path().to_path_buf())]);
        let taken = |length: u64, finished: bool| {
            let listed = ListedTorrent {
                info_hash: "ab".repeat(20),
                finished,
                selected: HashSet::from([0]),
                files: vec![ListedFile {
                    position: 0,
                    path: path.clone(),
                    length,
                }],
            };
            taken_path(&new, None, &[listed], &folders, |_| None)
        };
        assert_eq!(taken(10, false), Some(path.clone()));
        assert_eq!(taken(0, false), None);
        assert_eq!(taken(10, true), None);
        std::fs::write(&path, b"0123456789").unwrap();
        assert_eq!(taken(10, true), Some(path.clone()));
    }

    #[test]
    fn missing_metadata_fails_closed_for_non_empty_and_unselected_files() {
        let dir = tempfile::tempdir().unwrap();
        let data = vec![5u8; PIECE];
        let files: [(&str, &[u8]); 2] = [("a.bin", &data), ("b.bin", &data)];
        let new = layout_in(dir.path(), &files, MetaVersion::V1, PIECE);
        let path_a = dir.path().join("a.bin");
        let path_b = dir.path().join("b.bin");
        let folders = HashMap::from([(dir.path().to_path_buf(), dir.path().to_path_buf())]);

        std::fs::write(&path_a, &data).unwrap();
        let finished_same_len = ListedTorrent {
            info_hash: "cd".repeat(20),
            finished: true,
            selected: HashSet::from([0]),
            files: vec![ListedFile {
                position: 0,
                path: path_a.clone(),
                length: PIECE as u64,
            }],
        };
        assert_eq!(
            taken_path(&new, None, &[finished_same_len], &folders, |_| None),
            Some(path_a.clone())
        );

        let unfinished_unselected = ListedTorrent {
            info_hash: "ef".repeat(20),
            finished: false,
            selected: HashSet::from([0]),
            files: vec![ListedFile {
                position: 1,
                path: path_b.clone(),
                length: PIECE as u64,
            }],
        };
        assert_eq!(
            taken_path(&new, None, &[unfinished_unselected], &folders, |_| None),
            Some(path_b)
        );
    }

    #[tokio::test]
    async fn a_hung_share_cannot_exhaust_all_global_folder_lookup_permits() {
        static LOOKUPS: Semaphore = Semaphore::const_new(32);
        let hung = (0..20).map(|n| PathBuf::from(format!("/Volumes/hung/sub{n}")));
        let keys = folder_keys(
            hung.collect(),
            Duration::from_millis(80),
            &LOOKUPS,
            |folder| {
                std::thread::sleep(Duration::from_secs(2));
                folder.to_path_buf()
            },
        )
        .await;
        assert_eq!(keys.len(), 20);
        assert!(LOOKUPS.available_permits() >= 32 - MAX_LOOKUPS_PER_ROOT);

        let local = HashSet::from([PathBuf::from("/local/./ok")]);
        let fast = folder_keys(local, Duration::from_secs(1), &LOOKUPS, |folder| {
            Path::new("/real").join(folder.file_name().unwrap())
        })
        .await;
        assert_eq!(fast[Path::new("/local/./ok")], Path::new("/real/ok"));
    }
}
