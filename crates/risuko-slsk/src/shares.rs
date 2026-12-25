use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use crate::types::{write_file_entry, RemoteFile};
use crate::wire::{compress, Writer};

const MAX_DEPTH: usize = 32;
const MAX_FILES: usize = 500_000;
const PARTIAL_SUFFIXES: [&str; 7] = [
    ".part",
    ".met",
    ".slsk-part",
    ".risuko",
    ".crdownload",
    ".!qb",
    ".!ut",
];

#[derive(Debug, Clone)]
struct Entry {
    name: String,
    key: Arc<str>,
    size: u64,
    real: PathBuf,
}

#[derive(Default)]
struct Index {
    roots: Vec<PathBuf>,
    folders: BTreeMap<String, Vec<Entry>>,
    files: HashMap<String, Entry>,
    unreadable: u32,
    ticket: u64,
    listing: OnceLock<Arc<Vec<u8>>>,
    listing_frame: OnceLock<Arc<Vec<u8>>>,
}

#[derive(Default)]
pub struct SharedIndex {
    inner: RwLock<Index>,
    tickets: AtomicU64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedFile {
    pub virtual_path: String,
    pub size: u64,
    pub real_path: PathBuf,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShareCounts {
    pub folders: u32,
    pub files: u32,
    pub unreadable: u32,
}

pub fn validate_root(root: &Path) -> Result<PathBuf, String> {
    let canonical = root
        .canonicalize()
        .map_err(|error| format!("{}: {error}", root.display()))?;
    if !canonical.is_dir() {
        return Err(format!("{} is not a folder", root.display()));
    }
    if canonical.parent().is_none() {
        return Err("a filesystem root cannot be shared".into());
    }
    if dirs_home().is_some_and(|home| home.starts_with(&canonical)) {
        return Err("the home folder or a parent of it cannot be shared".into());
    }
    Ok(canonical)
}

fn dirs_home() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var)
        .map(PathBuf::from)
        .and_then(|path| path.canonicalize().ok())
}

#[cfg(windows)]
fn is_os_hidden(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x406 != 0
}

#[cfg(not(windows))]
fn is_os_hidden(_meta: &std::fs::Metadata) -> bool {
    false
}

fn is_hidden(name: &str) -> bool {
    name.starts_with('.')
        || PARTIAL_SUFFIXES
            .iter()
            .any(|suffix| name.to_ascii_lowercase().ends_with(suffix))
}

struct Scan<'a> {
    index: &'a mut Index,
    limit: usize,
}

fn scan(root: &Path, prefix: &str, out: &mut Scan<'_>, depth: usize) {
    if depth > MAX_DEPTH || out.index.files.len() >= out.limit {
        return;
    }
    let Ok(read) = std::fs::read_dir(root) else {
        out.index.unreadable += 1;
        return;
    };
    let mut subdirs = Vec::new();
    let mut entries = Vec::new();
    for item in read {
        let Ok(item) = item else {
            out.index.unreadable += 1;
            continue;
        };
        let name = item.file_name().to_string_lossy().into_owned();
        if is_hidden(&name) || name.contains('\\') {
            continue;
        }
        let Ok(kind) = item.file_type() else {
            out.index.unreadable += 1;
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            let Ok(meta) = item.metadata() else {
                out.index.unreadable += 1;
                continue;
            };
            if is_os_hidden(&meta) {
                continue;
            }
            subdirs.push((name, item.path()));
        } else if kind.is_file() {
            let Ok(meta) = item.metadata() else {
                out.index.unreadable += 1;
                continue;
            };
            if is_os_hidden(&meta) {
                continue;
            }
            entries.push(Entry {
                key: Arc::from(""),
                name,
                size: meta.len(),
                real: item.path(),
            });
        }
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries.truncate(out.limit.saturating_sub(out.index.files.len()));
    for entry in &mut entries {
        let virtual_path = format!("{prefix}\\{}", entry.name);
        entry.key = Arc::from(virtual_path.to_lowercase().replace('\\', " "));
        out.index.files.insert(virtual_path, entry.clone());
    }
    out.index.folders.insert(prefix.to_string(), entries);
    subdirs.sort();
    for (name, path) in subdirs {
        scan(&path, &format!("{prefix}\\{name}"), out, depth + 1);
    }
}

fn unused_name(base: &str, used: &mut HashSet<String>) -> String {
    let mut name = base.to_string();
    let mut count = 1;
    while !used.insert(name.to_lowercase()) {
        count += 1;
        name = format!("{base} ({count})");
    }
    name
}

fn build_index(roots: &[PathBuf], limit: usize) -> Index {
    let mut index = Index::default();
    let mut used = HashSet::new();
    for root in roots {
        let Ok(root) = validate_root(root) else {
            index.unreadable += 1;
            continue;
        };
        if index.roots.contains(&root) {
            continue;
        }
        let base = root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "share".into());
        let name = unused_name(&base, &mut used);
        index.roots.push(root.clone());
        let mut out = Scan {
            index: &mut index,
            limit,
        };
        scan(&root, &name, &mut out, 0);
    }
    index
}

fn counts_of(index: &Index) -> ShareCounts {
    ShareCounts {
        folders: index.folders.len() as u32,
        files: index.files.len() as u32,
        unreadable: index.unreadable,
    }
}

impl SharedIndex {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    // A ticket taken when the settings are read keeps a slow old scan from replacing a newer one
    pub fn ticket(&self) -> u64 {
        self.tickets.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn rescan(&self, roots: &[PathBuf]) -> ShareCounts {
        self.rescan_as(self.ticket(), roots)
    }

    pub fn rescan_as(&self, ticket: u64, roots: &[PathBuf]) -> ShareCounts {
        let mut index = build_index(roots, MAX_FILES);
        index.ticket = ticket;
        let Ok(mut guard) = self.inner.write() else {
            return ShareCounts::default();
        };
        if ticket > guard.ticket {
            *guard = index;
        }
        counts_of(&guard)
    }

    pub fn counts(&self) -> ShareCounts {
        self.inner
            .read()
            .map(|index| counts_of(&index))
            .unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.counts().files == 0
    }

    pub(crate) fn indexed_entry(&self, virtual_path: &str) -> Option<(PathBuf, u64)> {
        let index = self.inner.read().ok()?;
        index
            .files
            .get(virtual_path)
            .map(|entry| (entry.real.clone(), entry.size))
    }

    pub(crate) fn indexed_path(&self, virtual_path: &str) -> Option<PathBuf> {
        let index = self.inner.read().ok()?;
        index
            .files
            .get(virtual_path)
            .map(|entry| entry.real.clone())
    }

    pub fn resolve(&self, virtual_path: &str) -> Option<SharedFile> {
        let real = self.indexed_path(virtual_path)?;
        let meta = std::fs::symlink_metadata(&real).ok()?;
        if !meta.is_file() || real.canonicalize().ok()? != real {
            return None;
        }
        Some(SharedFile {
            virtual_path: virtual_path.to_string(),
            size: meta.len(),
            real_path: real,
        })
    }

    pub fn open(&self, virtual_path: &str) -> Option<(File, SharedFile)> {
        let real = self.indexed_path(virtual_path)?;
        let (file, size) = crate::handle::open_exact(&real)?;
        let shared = SharedFile {
            virtual_path: virtual_path.to_string(),
            size,
            real_path: real,
        };
        Some((file, shared))
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<RemoteFile> {
        let mut include = Vec::new();
        let mut exclude = Vec::new();
        for term in query.to_lowercase().split_whitespace() {
            match term.strip_prefix('-') {
                Some(word) if !word.is_empty() => exclude.push(word.to_string()),
                Some(_) => {}
                None => include.push(term.trim_start_matches('*').to_string()),
            }
        }
        if include.is_empty() || include.iter().all(String::is_empty) {
            return Vec::new();
        }
        let Ok(index) = self.inner.read() else {
            return Vec::new();
        };
        let mut hits = Vec::new();
        for (path, entry) in &index.files {
            let lower: &str = &entry.key;
            if include.iter().all(|term| lower.contains(term.as_str()))
                && !exclude.iter().any(|term| lower.contains(term.as_str()))
            {
                hits.push(RemoteFile {
                    path: path.clone(),
                    size: entry.size,
                    attributes: Vec::new(),
                });
                if hits.len() >= limit {
                    break;
                }
            }
        }
        hits
    }

    fn write_folders<'a>(
        mut writer: Writer,
        folders: impl Iterator<Item = (&'a String, &'a Vec<Entry>)> + Clone,
    ) -> Writer {
        writer = writer.u32(folders.clone().count() as u32);
        for (path, entries) in folders {
            writer = writer.str(path).u32(entries.len() as u32);
            for entry in entries {
                writer = write_file_entry(writer, &entry.name, entry.size, &[]);
            }
        }
        writer
    }

    pub fn listing(&self) -> Arc<Vec<u8>> {
        let Ok(index) = self.inner.read() else {
            return Arc::new(compress(&Writer::new().u32(0).u32(0).u32(0).finish()));
        };
        index
            .listing
            .get_or_init(|| {
                let writer = Self::write_folders(Writer::new(), index.folders.iter());
                Arc::new(compress(&writer.u32(0).u32(0).finish()))
            })
            .clone()
    }

    pub(crate) fn listing_frame(&self, code: u32) -> Arc<Vec<u8>> {
        let Ok(index) = self.inner.read() else {
            let empty = compress(&Writer::new().u32(0).u32(0).u32(0).finish());
            return Arc::new(Writer::new().raw(&empty).frame32(code));
        };
        index
            .listing_frame
            .get_or_init(|| {
                let payload = index.listing.get_or_init(|| {
                    let writer = Self::write_folders(Writer::new(), index.folders.iter());
                    Arc::new(compress(&writer.u32(0).u32(0).finish()))
                });
                Arc::new(Writer::new().raw(payload).frame32(code))
            })
            .clone()
    }

    pub fn encode_folder(&self, token: u32, folder: &str) -> Vec<u8> {
        let prefix = format!("{folder}\\");
        let Ok(index) = self.inner.read() else {
            return compress(&Writer::new().u32(token).str(folder).u32(0).finish());
        };
        let selected = index
            .folders
            .iter()
            .filter(|(path, _)| path.as_str() == folder || path.starts_with(&prefix));
        let writer = Self::write_folders(Writer::new().u32(token).str(folder), selected);
        compress(&writer.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{parse_folder_contents, parse_shared_list};

    fn fixture() -> (tempfile::TempDir, Arc<SharedIndex>) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Music");
        std::fs::create_dir_all(root.join("Album One")).unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        std::fs::write(root.join("Album One").join("Track 01.flac"), b"aaaa").unwrap();
        std::fs::write(root.join("Album One").join("cover.jpg"), b"jj").unwrap();
        std::fs::write(root.join("Album One").join("half.mp3.part"), b"p").unwrap();
        std::fs::write(root.join("Album One").join("half.iso.CRDOWNLOAD"), b"p").unwrap();
        std::fs::write(root.join(".secret"), b"s").unwrap();
        std::fs::write(root.join(".hidden").join("x.txt"), b"x").unwrap();
        std::fs::write(root.join("top.txt"), b"t").unwrap();
        let index = SharedIndex::new();
        index.rescan(&[root]);
        (dir, index)
    }

    #[test]
    fn scan_skips_hidden_and_partial_files() {
        let (_dir, index) = fixture();
        assert_eq!(index.counts().files, 3);
        assert!(index.resolve("Music\\.secret").is_none());
        assert!(index.resolve("Music\\Album One\\half.mp3.part").is_none());
        assert!(index.resolve("Music\\Album One\\Track 01.flac").is_some());
    }

    #[test]
    fn resolve_never_accepts_traversal_or_absolute_paths() {
        let (dir, index) = fixture();
        assert!(index.resolve("Music\\..\\Music\\top.txt").is_none());
        assert!(index.resolve("Music\\Album One\\..\\top.txt").is_none());
        let absolute = dir.path().join("Music").join("top.txt");
        assert!(index.resolve(&absolute.to_string_lossy()).is_none());
        assert!(index.resolve("top.txt").is_none());
    }

    #[test]
    fn empty_roots_share_nothing() {
        let index = SharedIndex::new();
        assert_eq!(index.rescan(&[]), ShareCounts::default());
        assert!(index.is_empty());
        assert!(index.search("anything", 10).is_empty());
    }

    #[test]
    fn search_requires_all_terms_and_honours_exclusions() {
        let (_dir, index) = fixture();
        assert_eq!(index.search("album track", 10).len(), 1);
        assert_eq!(index.search("album -cover", 10).len(), 1);
        assert!(index.search("album nonsense", 10).is_empty());
        assert!(index.search("-album", 10).is_empty());
    }

    #[test]
    fn listing_and_folder_contents_decode_with_the_client_parsers() {
        let (_dir, index) = fixture();
        let dirs = parse_shared_list(&index.listing()).unwrap();
        let paths: Vec<_> = dirs.iter().map(|dir| dir.path.as_str()).collect();
        assert_eq!(paths, ["Music", "Music\\Album One"]);
        assert_eq!(dirs[1].files[0].path, "Music\\Album One\\Track 01.flac");
        let (token, folder, sub) =
            parse_folder_contents(&index.encode_folder(9, "Music\\Album One")).unwrap();
        assert_eq!(
            (token, folder.as_str(), sub.len()),
            (9, "Music\\Album One", 1)
        );
    }

    #[test]
    fn a_rescan_replaces_the_cached_listing() {
        let (_dir, index) = fixture();
        assert!(!parse_shared_list(&index.listing()).unwrap().is_empty());
        index.rescan(&[]);
        assert!(parse_shared_list(&index.listing()).unwrap().is_empty());
    }

    #[test]
    fn folder_listings_stop_at_the_file_limit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Music");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        for name in ["a", "b", "c", "sub/d", "sub/e"] {
            std::fs::write(root.join(name), b"x").unwrap();
        }
        let index = build_index(&[root], 2);
        assert_eq!(index.files.len(), 2);
        assert_eq!(index.folders.values().map(Vec::len).sum::<usize>(), 2);
    }

    #[test]
    fn folders_with_the_same_name_never_share_a_virtual_name() {
        let dir = tempfile::tempdir().unwrap();
        let roots: Vec<PathBuf> = ["a/Music", "b/Music", "c/Music (2)"]
            .iter()
            .enumerate()
            .map(|(at, path)| {
                let root = dir.path().join(path);
                std::fs::create_dir_all(&root).unwrap();
                std::fs::write(root.join(format!("{at}.mp3")), b"x").unwrap();
                root
            })
            .collect();
        let index = SharedIndex::new();
        let counts = index.rescan(&roots);
        assert_eq!((counts.folders, counts.files), (3, 3));
        assert!(index.resolve("Music\\0.mp3").is_some());
        assert!(index.resolve("Music (2)\\1.mp3").is_some());
        assert!(index.resolve("Music (2) (2)\\2.mp3").is_some());
    }

    #[test]
    fn a_slow_old_scan_cannot_restore_a_removed_folder() {
        let (dir, index) = fixture();
        let older = index.ticket();
        let newer = index.ticket();
        index.rescan_as(newer, &[]);
        let counts = index.rescan_as(older, &[dir.path().join("Music")]);
        assert_eq!(counts.files, 0);
        assert!(index.resolve("Music\\top.txt").is_none());
    }

    #[test]
    fn folders_that_cannot_be_read_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let index = SharedIndex::new();
        let counts = index.rescan(&[dir.path().join("missing")]);
        assert_eq!((counts.files, counts.unreadable), (0, 1));
    }

    #[test]
    fn a_directory_swapped_for_a_link_is_not_served() {
        let (dir, index) = fixture();
        let album = dir.path().join("Music").join("Album One");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("Track 01.flac"), b"secret").unwrap();
        assert!(index.open("Music\\Album One\\Track 01.flac").is_some());
        std::fs::remove_dir_all(&album).unwrap();
        if !link_directory(&outside, &album) {
            return;
        }
        assert!(index.open("Music\\Album One\\Track 01.flac").is_none());
        assert!(index.resolve("Music\\Album One\\Track 01.flac").is_none());
    }

    #[cfg(unix)]
    fn link_directory(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }

    #[cfg(windows)]
    fn link_directory(target: &Path, link: &Path) -> bool {
        std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .is_ok_and(|output| output.status.success())
    }

    #[test]
    fn refuses_filesystem_roots_and_files() {
        assert!(validate_root(Path::new("/")).is_err());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, b"x").unwrap();
        assert!(validate_root(&file).is_err());
        assert!(validate_root(&dir.path().join("missing")).is_err());
        if let Some(home) = dirs_home() {
            assert!(validate_root(&home).is_err());
            if let Some(parent) = home.parent() {
                assert!(validate_root(parent).is_err());
            }
        }
    }

    #[test]
    fn hard_linked_shared_files_open_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("origin.flac");
        std::fs::write(&outside, b"audio").unwrap();
        let root = dir.path().join("Music");
        std::fs::create_dir_all(&root).unwrap();
        let linked = root.join("linked.flac");
        if std::fs::hard_link(&outside, &linked).is_err() {
            return;
        }
        let index = SharedIndex::new();
        index.rescan(&[root]);
        let (mut file, shared) = index
            .open("Music\\linked.flac")
            .expect("hard link rejected");
        assert_eq!(shared.size, 5);
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut file, &mut buf).unwrap();
        assert_eq!(buf, b"audio");
    }
}
