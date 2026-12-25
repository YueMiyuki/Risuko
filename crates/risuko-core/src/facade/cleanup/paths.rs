use std::cmp::Reverse;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use risuko_engine::engine::slsk;
use risuko_engine::engine::task::{DownloadTask, TaskKind};
use risuko_engine::engine::torrent::disk_component;

const IGNORES_CASE: bool = cfg!(windows);

struct Folder {
    path: String,
    ignores_case: bool,
}

impl Folder {
    fn new(path: &str) -> Self {
        Self {
            path: normalize(path.trim()),
            ignores_case: IGNORES_CASE,
        }
    }

    fn holds(&self, path: &str) -> bool {
        let path = normalize(path);
        if path.split('/').any(|part| part == "..") {
            return false;
        }
        if self.path.is_empty() {
            return !path.is_empty();
        }
        let dir = self.path.trim_end_matches('/');
        let Some((start, rest)) = path.split_at_checked(dir.len()) else {
            return false;
        };
        let is_same = if self.ignores_case {
            start.eq_ignore_ascii_case(dir)
        } else {
            start == dir
        };
        is_same && rest.len() > 1 && rest.starts_with('/')
    }
}

fn normalize(path: &str) -> String {
    let is_slash = |c: char| matches!(c, '/' | '\\');
    let slashes = path.chars().take_while(|c| is_slash(*c)).count();
    // Two slashes at the start name a Windows server
    let start = match slashes {
        0 => "",
        2 if path.len() > 2 => "//",
        _ => "/",
    };
    let parts = path.split(is_slash).filter(|part| !part.is_empty());
    let parts: Vec<&str> = parts.collect();
    format!("{start}{}", parts.join("/"))
}

pub(super) fn own_paths(task: &DownloadTask, has_final_files: bool) -> Vec<String> {
    let dir = Folder::new(&task.dir);
    // Until it finishes, a Soulseek task owns its partial file and not whatever has its final name
    if task.kind == TaskKind::Slsk && !has_final_files {
        let part = task
            .link()
            .and_then(|link| slsk::partial_path_for_uri(link, task.dir.trim()));
        let part = part.map(|part| part.to_string_lossy().into_owned());
        return part.filter(|part| dir.holds(part)).into_iter().collect();
    }
    let mut seen = HashSet::new();
    let selected = task.files.iter().filter(|file| file.selected);
    selected
        .map(|file| file.path.trim())
        .filter(|path| dir.holds(path) && seen.insert(*path))
        .map(String::from)
        .collect()
}

pub(super) fn own_folder(task: &DownloadTask) -> Option<PathBuf> {
    let name = disk_component(task.bt_name.as_deref()?.trim());
    let is_plain = !matches!(name.as_str(), "" | "." | "..") && !name.contains(['/', '\\']);
    let dir = Folder::new(&task.dir);
    if task.files.len() < 2 || !is_plain || dir.path.is_empty() {
        return None;
    }
    let folder = Folder::new(&format!("{}/{name}", dir.path));
    let mut paths = task.files.iter().map(|file| file.path.trim());
    let holds_all = paths.all(|path| folder.holds(path));
    holds_all.then(|| folder.path.into())
}

pub(super) fn folders_above(paths: &[String], dir: &str) -> Vec<PathBuf> {
    let dir = Folder::new(dir);
    if dir.path.is_empty() {
        return Vec::new();
    }
    let mut folders = BTreeSet::new();
    for path in paths {
        let parents = Path::new(path).ancestors().skip(1);
        for parent in parents.take_while(|parent| dir.holds(&parent.to_string_lossy())) {
            folders.insert((Reverse(parent.as_os_str().len()), parent.to_path_buf()));
        }
    }
    folders.into_iter().map(|(_, folder)| folder).collect()
}

// Other clients and older versions keep a copy of the torrent next to its files
pub(super) fn torrent_copies(task: &DownloadTask) -> Vec<PathBuf> {
    let files = task.files.iter();
    let links = files.clone().flat_map(|file| &file.uris);
    let links = links.map(|link| &link.uri).chain(&task.uris);
    let hashes: BTreeSet<String> = links
        .filter_map(|link| hash_in_magnet(link))
        .chain(task.info_hash.iter().map(|hash| hash.to_ascii_lowercase()))
        .collect();
    let parents = files.filter_map(|file| Path::new(file.path.trim()).parent());
    let dirs: BTreeSet<&Path> = parents
        .chain([Path::new(task.dir.trim())])
        .filter(|dir| !dir.as_os_str().is_empty())
        .collect();
    let copies = |dir: &Path| {
        let names = |hash| {
            [
                format!("{hash}.torrent"),
                format!("[metadata]{hash}.torrent"),
            ]
        };
        let names = hashes.iter().flat_map(names);
        names.map(|name| dir.join(name)).collect::<Vec<_>>()
    };
    dirs.into_iter().flat_map(copies).collect()
}

fn hash_in_magnet(link: &str) -> Option<String> {
    const TOPIC: &str = "urn:btih:";
    let start = link.to_ascii_lowercase().find(TOPIC)? + TOPIC.len();
    let hash = link[start..].split(['&', '#', ' ']).next()?;
    let hash = hash.parse::<risuko_bt::Id20>().ok()?;
    Some(hash.to_hex())
}

#[cfg(test)]
mod tests {
    use super::*;
    use risuko_engine::engine::task::{DownloadFile, FileUri};

    fn task(kind: TaskKind, paths: &[&str]) -> DownloadTask {
        let file = |path: &&str| DownloadFile::only(path.to_string(), 1, &[]);
        DownloadTask {
            kind,
            dir: "/downloads".into(),
            files: paths.iter().map(file).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn a_torrent_owns_its_folder_only_when_it_holds_all_its_files() {
        let folder = |name: &str, paths: &[&str]| {
            own_folder(&DownloadTask {
                bt_name: Some(name.into()),
                ..task(TaskKind::Torrent, paths)
            })
        };
        let inside = ["/downloads/Album/01.flac", "/downloads/Album/02.flac"];
        assert_eq!(folder("Album", &inside), Some("/downloads/Album".into()));
        assert_eq!(folder("Album", &inside[..1]), None);
        assert_eq!(folder("Album", &[inside[0], "/downloads/02.flac"]), None);
        assert_eq!(folder("..", &["/downloads/a", "/downloads/../b"]), None);
    }

    #[test]
    fn only_chosen_files_below_the_download_folder_are_listed() {
        let mut album = task(
            TaskKind::Torrent,
            &[
                "/downloads/Album/disc1/01.flac",
                "/downloads/Album/02.flac",
                "/downloads/Album/03.flac",
                "/downloads/../secret.txt",
                "/downloads",
            ],
        );
        album.files[2].selected = false;
        let own = own_paths(&album, true);
        assert_eq!(
            own,
            ["/downloads/Album/disc1/01.flac", "/downloads/Album/02.flac"]
        );
        assert_eq!(
            folders_above(&own, &album.dir),
            ["/downloads/Album/disc1", "/downloads/Album"].map(PathBuf::from)
        );
    }

    #[test]
    fn an_unfinished_soulseek_task_never_targets_a_file_with_its_final_name() {
        let mut song = task(TaskKind::Slsk, &["/downloads/song.mp3"]);
        let link = "slsk://bob/Music/song.mp3?size=3".to_string();
        song.files[0].uris = vec![FileUri::waiting(link)];
        let own = own_paths(&song, false);
        assert_eq!(own.len(), 1);
        assert!(own[0].contains("song.mp3.") && own[0].ends_with(".part"));
        assert_eq!(own_paths(&song, true), ["/downloads/song.mp3"]);
    }

    #[test]
    fn copies_of_a_torrent_are_named_after_its_hash() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let magnet = format!("magnet:?dn=x&xt=urn:btih:{}&tr=y", hash.to_uppercase());
        let copies = torrent_copies(&DownloadTask {
            uris: vec![magnet, "magnet:?xt=urn:btih:nothing".into()],
            ..task(TaskKind::Torrent, &["/downloads/Album/01.flac"])
        });
        let names = [
            format!("{hash}.torrent"),
            format!("[metadata]{hash}.torrent"),
        ];
        let expected = ["/downloads", "/downloads/Album"].map(Path::new);
        let expected = expected
            .iter()
            .flat_map(|dir| names.iter().map(|name| dir.join(name)));
        assert_eq!(copies, expected.collect::<Vec<_>>());
    }

    #[test]
    fn windows_paths_are_compared_like_windows_does() {
        let server = r"\\server\share\downloads\file.bin";
        assert_eq!(normalize(server), "//server/share/downloads/file.bin");
        assert_eq!(normalize(r"\\server\share\"), "//server/share");
        assert_eq!(normalize("///downloads///a.bin"), "/downloads/a.bin");

        let folder = |ignores_case| Folder {
            ignores_case,
            ..Folder::new(r"C:\Downloads")
        };
        let track = r"c:\downloads\Album\track.flac";
        assert!(folder(true).holds(track) && !folder(false).holds(track));
        assert!(!folder(true).holds(r"c:\downloads"));
        assert!(Folder::new("/").holds("/a") && !Folder::new("/").holds("/"));
    }
}
