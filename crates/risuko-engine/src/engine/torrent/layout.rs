use std::collections::HashSet;
use std::path::Path;

use serde_json::{Map, Value};

use super::bt;
use crate::engine::options::json_bool;

pub(crate) fn in_subfolder(options: &Map<String, Value>) -> bool {
    options
        .get("bt-create-subfolder")
        .and_then(json_bool)
        .unwrap_or(true)
}

pub fn adopt_stripped_v2_layout(meta: &bt::TorrentMeta, options: &Map<String, Value>) -> usize {
    use bt::storage::file_info::FileSet;
    if options.get("risuko-seed-in-place").and_then(json_bool) == Some(true) {
        return 0;
    }
    let info = &meta.info;
    if meta.meta_version != bt::core::MetaVersion::V2 || info.single_file_mode {
        return 0;
    }
    let Some(dir) = options.get("dir").and_then(Value::as_str) else {
        return 0;
    };
    let root = bt::torrent_root(info, Path::new(dir), in_subfolder(options));
    let mut stripped = info.clone();
    for file in &mut stripped.files {
        if file.path.len() > 1 && file.path[0] == info.name {
            file.path.remove(0);
        }
    }
    let current = FileSet::from_meta(info, &root);
    let legacy = FileSet::from_meta(&stripped, &root);
    let taken: HashSet<&Path> = current.files().iter().map(|f| f.path.as_path()).collect();
    let mut moved = 0;
    for (new, old) in current.files().iter().zip(legacy.files()) {
        if new.padding
            || new.length == 0
            || new.path == old.path
            || taken.contains(old.path.as_path())
            || std::fs::symlink_metadata(&new.path).is_ok()
            || !std::fs::symlink_metadata(&old.path)
                .is_ok_and(|m| m.is_file() && m.len() == new.length)
        {
            continue;
        }
        let renamed = new
            .path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::rename(&old.path, &new.path));
        if let Err(e) = renamed {
            tracing::warn!(
                "could not move {} to {}: {e}",
                old.path.display(),
                new.path.display()
            );
            continue;
        }
        moved += 1;
        for parent in old.path.ancestors().skip(1) {
            if parent == root || std::fs::remove_dir(parent).is_err() {
                break;
            }
        }
    }
    moved
}

pub fn adopt_legacy_disk_names(meta: &bt::TorrentMeta, options: &Map<String, Value>) -> usize {
    use bt::core::metainfo::{fs_component, legacy_fs_component};
    let info = &meta.info;
    let Some(dir) = options.get("dir").and_then(Value::as_str).map(Path::new) else {
        return 0;
    };
    let in_subfolder = !info.single_file_mode && in_subfolder(options);
    let (root, legacy_root) = if in_subfolder {
        (
            dir.join(&*fs_component(&info.name)),
            dir.join(&*legacy_fs_component(&info.name)),
        )
    } else {
        (dir.to_path_buf(), dir.to_path_buf())
    };
    let exists = |path: &Path| std::fs::symlink_metadata(path).is_ok();
    let mut moved = 0;
    let mut old_root = legacy_root.clone();
    if root != legacy_root && !exists(&root) && legacy_root.is_dir() {
        match std::fs::rename(&legacy_root, &root) {
            Ok(()) => {
                moved += 1;
                old_root = root.clone();
            }
            Err(e) => tracing::warn!(
                "could not move {} to {}: {e}",
                legacy_root.display(),
                root.display()
            ),
        }
    }
    for file in &info.files {
        if file.padding || file.length == 0 || file.path.is_empty() {
            continue;
        }
        let (mut new, mut old) = (root.clone(), old_root.clone());
        for component in &file.path {
            new.push(&*fs_component(component));
            old.push(&*legacy_fs_component(component));
        }
        if new == old
            || exists(&new)
            || !std::fs::symlink_metadata(&old).is_ok_and(|m| m.is_file() && m.len() <= file.length)
        {
            continue;
        }
        let renamed = new
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::rename(&old, &new));
        if let Err(e) = renamed {
            tracing::warn!("could not move {} to {}: {e}", old.display(), new.display());
            continue;
        }
        moved += 1;
        for parent in old.ancestors().skip(1) {
            if parent == dir || parent == root || std::fs::remove_dir(parent).is_err() {
                break;
            }
        }
    }
    moved
}

pub fn disk_component(name: &str) -> String {
    bt::core::metainfo::fs_component(name).into_owned()
}

pub fn disk_path(rel: &str) -> String {
    map_path_components(rel, disk_component)
}

fn map_path_components(rel: &str, map: impl Fn(&str) -> String) -> String {
    rel.split('/').map(map).collect::<Vec<_>>().join("/")
}

#[cfg(test)]
mod tests {
    #[cfg(not(windows))]
    use super::super::test_torrents::v1_torrent;
    use super::*;

    fn v2_torrent(source: &Path) -> Vec<u8> {
        bt::create::create_torrent(
            source,
            &bt::create::CreateOptions {
                version: bt::core::MetaVersion::V2,
                ..Default::default()
            },
            |_, _| {},
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap()
        .bytes
    }

    fn write(path: &Path, body: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn dir_options(dir: &Path) -> Map<String, Value> {
        let mut options = Map::new();
        options.insert("dir".into(), Value::String(dir.to_string_lossy().into()));
        options
    }

    fn parsed(data: &[u8]) -> bt::TorrentMeta {
        bt::parse_torrent(data).unwrap()
    }

    #[test]
    fn restore_moves_files_out_of_the_stripped_v2_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source/Pack");
        write(&source.join("Pack/a.bin"), b"aaaa");
        write(&source.join("Pack/sub/b.bin"), b"bbbbbb");
        write(&source.join("c.bin"), b"cc");
        let torrent = v2_torrent(&source);

        let downloads = tmp.path().join("downloads");
        let root = downloads.join("Pack");
        write(&root.join("a.bin"), b"aaaa");
        write(&root.join("sub/b.bin"), b"bbbbbb");
        write(&root.join("c.bin"), b"cc");
        let options = dir_options(&downloads);

        assert_eq!(adopt_stripped_v2_layout(&parsed(&torrent), &options), 2);
        assert_eq!(std::fs::read(root.join("Pack/a.bin")).unwrap(), b"aaaa");
        assert_eq!(
            std::fs::read(root.join("Pack/sub/b.bin")).unwrap(),
            b"bbbbbb"
        );
        assert_eq!(std::fs::read(root.join("c.bin")).unwrap(), b"cc");
        assert!(!root.join("a.bin").exists());
        assert!(!root.join("sub").exists());
        assert_eq!(adopt_stripped_v2_layout(&parsed(&torrent), &options), 0);
    }

    #[test]
    fn restore_leaves_files_that_do_not_fit_the_stripped_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source/Pack");
        write(&source.join("Pack/a.bin"), b"aaaa");
        write(&source.join("Pack/b.bin"), b"bbbb");
        write(&source.join("b.bin"), b"top!");
        let torrent = v2_torrent(&source);

        let downloads = tmp.path().join("downloads");
        let root = downloads.join("Pack");
        write(&root.join("a.bin"), b"short");
        write(&root.join("b.bin"), b"top!");
        assert_eq!(
            adopt_stripped_v2_layout(&parsed(&torrent), &dir_options(&downloads)),
            0
        );
        assert!(root.join("a.bin").exists());
        assert!(root.join("b.bin").exists());

        std::fs::write(root.join("a.bin"), b"aaaa").unwrap();
        write(&root.join("Pack/a.bin"), b"new!");
        assert_eq!(
            adopt_stripped_v2_layout(&parsed(&torrent), &dir_options(&downloads)),
            0
        );
        assert_eq!(std::fs::read(root.join("Pack/a.bin")).unwrap(), b"new!");
    }

    #[test]
    fn seed_in_place_skips_stripped_v2_layout_adoption() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source/Pack");
        write(&source.join("Pack/a.bin"), b"aaaa");
        write(&source.join("c.bin"), b"cc");
        let torrent = v2_torrent(&source);

        let downloads = tmp.path().join("downloads");
        let root = downloads.join("Pack");
        write(&root.join("a.bin"), b"aaaa");
        write(&root.join("c.bin"), b"cc");
        let mut options = dir_options(&downloads);
        options.insert("risuko-seed-in-place".into(), Value::Bool(true));

        assert_eq!(adopt_stripped_v2_layout(&parsed(&torrent), &options), 0);
        assert!(root.join("a.bin").exists());
        assert!(!root.join("Pack/a.bin").exists());
    }

    #[cfg(not(windows))]
    #[test]
    fn restore_moves_files_saved_under_names_with_invisible_characters() {
        let tmp = tempfile::tempdir().unwrap();
        let downloads = tmp.path().join("downloads");
        let torrent = v1_torrent(
            "Pack\u{200B}",
            &[
                (&["a\u{202E}.bin"], b"aaaa"),
                (&["sub\u{FEFF}", "b.bin"], b"bbbbbb"),
                (&["plain.bin"], b"cc"),
            ],
        );
        let old = downloads.join("Pack\u{200B}");
        write(&old.join("a\u{202E}.bin"), b"aa");
        write(&old.join("sub\u{FEFF}/b.bin"), b"bbbbbb");
        write(&old.join("plain.bin"), b"cc");
        write(&old.join(".parts/kept"), b"p");

        assert_eq!(
            adopt_legacy_disk_names(&parsed(&torrent), &dir_options(&downloads)),
            3
        );
        let root = downloads.join("Pack_");
        assert!(!old.exists());
        assert_eq!(std::fs::read(root.join("a_.bin")).unwrap(), b"aa");
        assert_eq!(std::fs::read(root.join("sub_/b.bin")).unwrap(), b"bbbbbb");
        assert_eq!(std::fs::read(root.join("plain.bin")).unwrap(), b"cc");
        assert_eq!(std::fs::read(root.join(".parts/kept")).unwrap(), b"p");
        assert!(!root.join("sub\u{FEFF}").exists());
        assert_eq!(
            adopt_legacy_disk_names(&parsed(&torrent), &dir_options(&downloads)),
            0
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn restore_leaves_earlier_names_alone_when_the_current_ones_are_taken() {
        let tmp = tempfile::tempdir().unwrap();
        let downloads = tmp.path().join("downloads");
        let torrent = v1_torrent(
            "Pack",
            &[(&["a\u{200B}.bin"], b"aaaa"), (&["b\u{200B}.bin"], b"bbbb")],
        );
        let root = downloads.join("Pack");
        write(&root.join("a\u{200B}.bin"), b"old!");
        write(&root.join("a_.bin"), b"new!");
        write(&root.join("b\u{200B}.bin"), b"longer than the torrent says");
        assert_eq!(
            adopt_legacy_disk_names(&parsed(&torrent), &dir_options(&downloads)),
            0
        );
        assert_eq!(std::fs::read(root.join("a_.bin")).unwrap(), b"new!");
        assert!(root.join("a\u{200B}.bin").exists());
        assert!(root.join("b\u{200B}.bin").exists());

        let plain = v1_torrent("Plain", &[(&["a.bin"], b"aaaa")]);
        write(&downloads.join("Plain/a.bin"), b"aaaa");
        assert_eq!(
            adopt_legacy_disk_names(&parsed(&plain), &dir_options(&downloads)),
            0
        );
    }

    #[test]
    fn disk_path_maps_each_component() {
        let win = |c: &str| bt::core::metainfo::sanitize_windows_component(c);
        assert_eq!(
            map_path_components("CON/a:b/ok.txt", win),
            "_CON/a_b/ok.txt"
        );
        if !cfg!(windows) {
            assert_eq!(disk_path("a:b/c"), "a:b/c");
        }
        assert_eq!(disk_component("plain"), "plain");
    }
}
