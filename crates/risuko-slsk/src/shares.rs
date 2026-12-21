use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use crate::types::{write_file_entry, RemoteFile};
use crate::wire::{compress, Writer};

const MAX_DEPTH: usize = 32;
const MAX_FILES: usize = 500_000;
const PARTIAL_SUFFIXES: [&str; 4] = [".part", ".met", ".slsk-part", ".risuko"];

#[derive(Debug, Clone)]
struct Entry {
    name: String,
    key: Arc<str>,
    size: u64,
    real: PathBuf,
    root: usize,
}

#[derive(Default)]
struct Index {
    roots: Vec<PathBuf>,
    folders: BTreeMap<String, Vec<Entry>>,
    files: HashMap<String, Entry>,
    listing: OnceLock<Arc<Vec<u8>>>,
}

#[derive(Default)]
pub struct SharedIndex {
    inner: RwLock<Index>,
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
    if dirs_home().is_some_and(|home| canonical == home) {
        return Err("the home folder cannot be shared as a whole".into());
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

fn scan(root: &Path, prefix: &str, root_id: usize, index: &mut Index, depth: usize) {
    if depth > MAX_DEPTH || index.files.len() >= MAX_FILES {
        return;
    }
    let Ok(read) = std::fs::read_dir(root) else {
        return;
    };
    let mut subdirs = Vec::new();
    let mut entries = Vec::new();
    for item in read.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if is_hidden(&name) {
            continue;
        }
        let Ok(kind) = item.file_type() else { continue };
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            if item.metadata().map_or(true, |meta| is_os_hidden(&meta)) {
                continue;
            }
            subdirs.push((name, item.path()));
        } else if kind.is_file() {
            let Ok(meta) = item.metadata() else { continue };
            if is_os_hidden(&meta) {
                continue;
            }
            entries.push(Entry {
                key: Arc::from(""),
                name,
                size: meta.len(),
                real: item.path(),
                root: root_id,
            });
        }
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    for entry in &mut entries {
        let virtual_path = format!("{prefix}\\{}", entry.name);
        entry.key = Arc::from(virtual_path.to_lowercase().replace('\\', " "));
        if index.files.len() < MAX_FILES {
            index.files.insert(virtual_path, entry.clone());
        }
    }
    index.folders.insert(prefix.to_string(), entries);
    subdirs.sort();
    for (name, path) in subdirs {
        scan(
            &path,
            &format!("{prefix}\\{name}"),
            root_id,
            index,
            depth + 1,
        );
    }
}

impl SharedIndex {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn rescan(&self, roots: &[PathBuf]) -> ShareCounts {
        let mut index = Index::default();
        let mut used = HashMap::<String, usize>::new();
        for root in roots {
            let Ok(root) = validate_root(root) else {
                continue;
            };
            if index.roots.contains(&root) {
                continue;
            }
            let base = root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "share".into());
            let count = used.entry(base.clone()).or_default();
            *count += 1;
            let name = if *count == 1 {
                base
            } else {
                format!("{base} ({count})")
            };
            let id = index.roots.len();
            index.roots.push(root.clone());
            scan(&root, &name, id, &mut index, 0);
        }
        let counts = ShareCounts {
            folders: index.folders.len() as u32,
            files: index.files.len() as u32,
        };
        if let Ok(mut guard) = self.inner.write() {
            *guard = index;
        }
        counts
    }

    pub fn counts(&self) -> ShareCounts {
        self.inner
            .read()
            .map(|index| ShareCounts {
                folders: index.folders.len() as u32,
                files: index.files.len() as u32,
            })
            .unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.counts().files == 0
    }

    pub fn resolve(&self, virtual_path: &str) -> Option<SharedFile> {
        let index = self.inner.read().ok()?;
        let entry = index.files.get(virtual_path)?;
        let root = index.roots.get(entry.root)?;
        let meta = std::fs::symlink_metadata(&entry.real).ok()?;
        if !meta.is_file() {
            return None;
        }
        let canonical = entry.real.canonicalize().ok()?;
        if !canonical.starts_with(root) {
            return None;
        }
        Some(SharedFile {
            virtual_path: virtual_path.to_string(),
            size: meta.len(),
            real_path: canonical,
        })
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
    fn refuses_filesystem_roots_and_files() {
        assert!(validate_root(Path::new("/")).is_err());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, b"x").unwrap();
        assert!(validate_root(&file).is_err());
        assert!(validate_root(&dir.path().join("missing")).is_err());
    }
}
