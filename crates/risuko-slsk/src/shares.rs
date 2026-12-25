use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock, RwLockReadGuard};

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

struct Entry {
    path: Arc<str>,
    // The path in lower case with spaces between the parts, which searches look through
    key: Box<str>,
    size: u64,
    real: PathBuf,
}

impl Entry {
    fn name(&self) -> &str {
        self.path.rsplit('\\').next().unwrap_or(&self.path)
    }
}

#[derive(Default)]
struct Index {
    // Each folder's files are one run of `files`
    folders: BTreeMap<String, Range<usize>>,
    files: Vec<Entry>,
    by_path: HashMap<Arc<str>, usize>,
    unreadable: u32,
    ticket: u64,
    listing: OnceLock<Arc<Vec<u8>>>,
}

#[derive(Default)]
pub struct SharedIndex {
    inner: RwLock<Index>,
    tickets: AtomicU64,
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

fn scan(index: &mut Index, root: &Path, prefix: &str, limit: usize, depth: usize) {
    if depth > MAX_DEPTH || index.files.len() >= limit {
        return;
    }
    let Ok(read) = std::fs::read_dir(root) else {
        index.unreadable += 1;
        return;
    };
    let mut folders = Vec::new();
    let mut files = Vec::new();
    for item in read {
        let Ok((item, kind)) = item.and_then(|item| item.file_type().map(|kind| (item, kind)))
        else {
            index.unreadable += 1;
            continue;
        };
        let name = item.file_name().to_string_lossy().into_owned();
        if is_hidden(&name) || name.contains('\\') || !(kind.is_dir() || kind.is_file()) {
            continue;
        }
        let Ok(meta) = item.metadata() else {
            index.unreadable += 1;
            continue;
        };
        if is_os_hidden(&meta) {
            continue;
        }
        if kind.is_dir() {
            folders.push((name, item.path()));
        } else {
            files.push((name, meta.len(), item.path()));
        }
    }
    files.sort();
    files.truncate(limit.saturating_sub(index.files.len()));
    let start = index.files.len();
    for (name, size, real) in files {
        let path: Arc<str> = format!("{prefix}\\{name}").into();
        index.by_path.insert(path.clone(), index.files.len());
        index.files.push(Entry {
            key: path.to_lowercase().replace('\\', " ").into(),
            path,
            size,
            real,
        });
    }
    index
        .folders
        .insert(prefix.to_string(), start..index.files.len());
    folders.sort();
    for (name, path) in folders {
        scan(index, &path, &format!("{prefix}\\{name}"), limit, depth + 1);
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
    let mut seen = HashSet::new();
    let mut used = HashSet::new();
    for root in roots {
        let Ok(root) = validate_root(root) else {
            index.unreadable += 1;
            continue;
        };
        if !seen.insert(root.clone()) {
            continue;
        }
        let base = root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "share".into());
        let name = unused_name(&base, &mut used);
        scan(&mut index, &root, &name, limit, 0);
    }
    index
}

impl Index {
    fn counts(&self) -> ShareCounts {
        ShareCounts {
            folders: self.folders.len() as u32,
            files: self.files.len() as u32,
            unreadable: self.unreadable,
        }
    }

    fn write_folders<'a>(
        &self,
        mut writer: Writer,
        folders: impl Iterator<Item = (&'a String, &'a Range<usize>)> + Clone,
    ) -> Writer {
        writer = writer.u32(folders.clone().count() as u32);
        for (path, range) in folders {
            writer = writer.str(path).u32(range.len() as u32);
            for entry in &self.files[range.clone()] {
                writer = write_file_entry(writer, entry.name(), entry.size, &[]);
            }
        }
        writer
    }
}

impl SharedIndex {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn read(&self) -> RwLockReadGuard<'_, Index> {
        self.inner.read().unwrap_or_else(PoisonError::into_inner)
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
        let mut current = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        if ticket > current.ticket {
            *current = index;
        }
        current.counts()
    }

    pub fn counts(&self) -> ShareCounts {
        self.read().counts()
    }

    pub fn is_empty(&self) -> bool {
        self.read().files.is_empty()
    }

    // Only exact names the scan produced are found, so a peer's path never reaches the disk
    pub(crate) fn indexed(&self, path: &str) -> Option<(PathBuf, u64)> {
        let index = self.read();
        let entry = &index.files[*index.by_path.get(path)?];
        Some((entry.real.clone(), entry.size))
    }

    // The open file, where it is, and its size now
    pub(crate) fn open(&self, path: &str) -> Option<(File, PathBuf, u64)> {
        let (real, _) = self.indexed(path)?;
        let (file, size) = crate::handle::open_exact(&real)?;
        Some((file, real, size))
    }

    pub(crate) fn search(&self, query: &str, limit: usize) -> Vec<RemoteFile> {
        let query = query.to_lowercase();
        let mut include = Vec::new();
        let mut exclude = Vec::new();
        for term in query.split_whitespace() {
            match term.strip_prefix('-') {
                Some(word) if !word.is_empty() => exclude.push(word),
                Some(_) => {}
                None => include.push(term.trim_start_matches('*')),
            }
        }
        if include.iter().all(|term| term.is_empty()) {
            return Vec::new();
        }
        self.read()
            .files
            .iter()
            .filter(|entry| include.iter().all(|term| entry.key.contains(term)))
            .filter(|entry| !exclude.iter().any(|term| entry.key.contains(term)))
            .take(limit)
            .map(|entry| RemoteFile {
                path: entry.path.to_string(),
                size: entry.size,
                attributes: Vec::new(),
            })
            .collect()
    }

    // The whole list, compressed and framed once per scan
    pub(crate) fn listing_frame(&self, code: u32) -> Arc<Vec<u8>> {
        let index = self.read();
        index
            .listing
            .get_or_init(|| {
                let writer = index.write_folders(Writer::new(), index.folders.iter());
                let list = compress(&writer.u32(0).u32(0).finish());
                Arc::new(Writer::new().raw(&list).frame32(code))
            })
            .clone()
    }

    pub(crate) fn encode_folder(&self, token: u32, folder: &str) -> Vec<u8> {
        let prefix = format!("{folder}\\");
        let index = self.read();
        let selected = index
            .folders
            .iter()
            .filter(|(path, _)| path.as_str() == folder || path.starts_with(&prefix));
        let writer = index.write_folders(Writer::new().u32(token).str(folder), selected);
        compress(&writer.finish())
    }
}

#[cfg(test)]
mod tests;
