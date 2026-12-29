use std::cell::LazyCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use risuko_bt::storage::FileSet;
use risuko_bt::TorrentMeta;

use super::layout::{Layout, ListedFile, ListedTorrent};
use crate::engine::part_claim::fold_component;
use crate::engine::task::{DownloadTask, TaskKind, TaskStatus};

pub(super) fn file_names<'a>(paths: impl Iterator<Item = &'a Path>) -> HashSet<OsString> {
    paths
        .filter_map(Path::file_name)
        .map(fold_component)
        .collect()
}

pub(super) fn torrents_with_a_name_of(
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
                    length: file.length,
                })
            })
            .collect();
        if files.is_empty() {
            continue;
        }
        let selected = (task.files.iter().enumerate())
            .filter(|(_, file)| file.selected)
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

pub(super) fn root_above(path: &Path, inside: &Path) -> Option<PathBuf> {
    let depth = inside.components().count();
    path.ancestors().nth(depth).map(Path::to_path_buf)
}

pub(super) fn taken_path(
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
