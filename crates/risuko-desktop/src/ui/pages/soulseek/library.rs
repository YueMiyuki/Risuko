use std::collections::HashMap;
use std::ops::Range;

use risuko_engine::engine::slsk::{RemoteDir, RemoteFile};

use super::model::{Audio, File};

#[derive(Debug)]
pub struct Folder {
    pub path: String,
    key: String,
    pub files: Range<usize>,
    parent: Option<usize>,
    pub depth: usize,
    pub has_children: bool,
    pub is_open: bool,
}

#[derive(Debug)]
pub struct Library {
    pub user: String,
    pub folders: Vec<Folder>,
    pub files: Vec<File>,
}

fn shared_file(file: RemoteFile) -> File {
    let of = |wanted: u32| {
        let found = file.attributes.iter().find(|(code, _)| *code == wanted);
        found.map(|(_, value)| *value)
    };
    let audio = Audio {
        bitrate: of(0),
        duration: of(1),
        sample_rate: of(4),
        bit_depth: of(5),
    };
    File::new(file.path, file.size, audio)
}

impl Library {
    pub fn new(user: String, dirs: Vec<RemoteDir>) -> Self {
        let mut dirs: Vec<(String, RemoteDir)> = dirs
            .into_iter()
            .map(|dir| (dir.path.to_lowercase(), dir))
            .collect();
        dirs.sort_by(|a, b| a.0.cmp(&b.0));
        let mut files = Vec::new();
        let mut folders: Vec<Folder> = Vec::with_capacity(dirs.len());
        let mut places: HashMap<String, usize> = HashMap::with_capacity(dirs.len());
        for (key, dir) in dirs {
            // A folder sorts after all the folders above it, so they are known here
            let parent = key
                .rmatch_indices('\\')
                .find_map(|(cut, _)| places.get(&key[..cut]).copied());
            let depth = parent.map_or(0, |at| folders[at].depth + 1);
            if let Some(at) = parent {
                folders[at].has_children = true;
            }
            let start = files.len();
            files.extend(dir.files.into_iter().map(shared_file));
            places.insert(key.clone(), folders.len());
            folders.push(Folder {
                path: dir.path,
                key,
                files: start..files.len(),
                parent,
                depth,
                has_children: false,
                is_open: false,
            });
        }
        Self {
            user,
            folders,
            files,
        }
    }

    pub fn tree(&self, filter: &str) -> Vec<(usize, usize)> {
        let needle = filter.trim().to_lowercase();
        if !needle.is_empty() {
            return (0..self.folders.len())
                .filter_map(|at| {
                    let count = self.matching(at, &needle).len();
                    let is_named = self.folders[at].key.contains(&needle);
                    (is_named || count > 0).then_some((at, count))
                })
                .collect();
        }
        let mut is_listed = vec![false; self.folders.len()];
        let mut tree = Vec::new();
        for (at, folder) in self.folders.iter().enumerate() {
            is_listed[at] = folder
                .parent
                .is_none_or(|up| is_listed[up] && self.folders[up].is_open);
            if is_listed[at] {
                tree.push((at, folder.files.len()));
            }
        }
        tree
    }

    pub fn matching(&self, folder: usize, filter: &str) -> Vec<usize> {
        let Some(folder) = self.folders.get(folder) else {
            return Vec::new();
        };
        let needle = filter.trim().to_lowercase();
        let is_named = folder.key.contains(&needle);
        let files = folder.files.clone();
        files
            .filter(|id| is_named || self.files[*id].key.contains(&needle))
            .collect()
    }

    pub fn subtree(&self, path: &str) -> impl Iterator<Item = &File> {
        let target = path.trim_end_matches('\\').to_lowercase();
        let below = format!("{target}\\");
        let inside = self
            .folders
            .iter()
            .filter(move |folder| folder.key == target || folder.key.starts_with(&below));
        inside.flat_map(|folder| &self.files[folder.files.clone()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library(folders: &[(&str, &[&str])]) -> Library {
        let dirs = folders.iter().map(|(path, files)| RemoteDir {
            path: path.to_string(),
            files: files
                .iter()
                .map(|name| RemoteFile {
                    path: format!("{path}\\{name}"),
                    size: 1,
                    attributes: vec![(1, 225)],
                })
                .collect(),
        });
        Library::new("bob".into(), dirs.collect())
    }

    fn listed(library: &Library, filter: &str) -> Vec<usize> {
        library.tree(filter).iter().map(|(at, _)| *at).collect()
    }

    #[test]
    fn closed_folders_hide_what_is_below_them_whatever_the_case() {
        let mut library = library(&[
            ("Other", &["x.flac"]),
            ("Music", &[]),
            // Sorts between a folder and its children
            ("Music!", &[]),
            ("music\\Album", &["01.mp3"]),
            ("Music\\Album\\CD2", &["02.mp3"]),
        ]);
        assert_eq!(listed(&library, ""), [0, 1, 4]);
        library.folders[0].is_open = true;
        assert_eq!(listed(&library, ""), [0, 1, 2, 4]);
        library.folders[2].is_open = true;
        assert_eq!(listed(&library, ""), [0, 1, 2, 3, 4]);
        let folders = &library.folders;
        assert!(folders[0].has_children && !folders[1].has_children);
        assert_eq!((folders[3].depth, folders[3].parent), (2, Some(2)));
        assert_eq!(library.subtree("MUSIC\\album").count(), 2);
        assert_eq!(library.subtree("Mus").count(), 0);
        assert_eq!(library.files[0].audio.duration, Some(225));
        // A share that starts deep down is a root of its own
        let deep = self::library(&[("C:\\Users\\Music", &[]), ("C:\\Users\\Music\\A", &[])]);
        assert_eq!((deep.folders[0].depth, deep.folders[1].depth), (0, 1));
    }

    #[test]
    fn the_filter_finds_folders_and_file_names() {
        let library = library(&[("Album", &["01.mp3", "cover.jpg"]), ("Other", &["x.flac"])]);
        assert_eq!(listed(&library, "flac"), [1]);
        assert_eq!(library.tree("cover"), [(0, 1)]);
        assert_eq!(library.matching(0, " ALBUM ").len(), 2);
    }
}
