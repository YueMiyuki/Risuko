use super::*;
use crate::types::{parse_folder_contents, parse_shared_list};

fn listing(index: &SharedIndex) -> Vec<crate::types::RemoteDir> {
    parse_shared_list(&index.listing_frame(5)[8..]).unwrap()
}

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
    assert!(index.indexed("Music\\.secret").is_none());
    assert!(index.indexed("Music\\Album One\\half.mp3.part").is_none());
    assert!(index.indexed("Music\\Album One\\Track 01.flac").is_some());
}

#[test]
fn resolve_never_accepts_traversal_or_absolute_paths() {
    let (dir, index) = fixture();
    assert!(index.indexed("Music\\..\\Music\\top.txt").is_none());
    assert!(index.indexed("Music\\Album One\\..\\top.txt").is_none());
    let absolute = dir.path().join("Music").join("top.txt");
    assert!(index.indexed(&absolute.to_string_lossy()).is_none());
    assert!(index.indexed("top.txt").is_none());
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
    let dirs = listing(&index);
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
    assert!(!listing(&index).is_empty());
    index.rescan(&[]);
    assert!(listing(&index).is_empty());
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
    assert_eq!(index.folders.values().map(Range::len).sum::<usize>(), 2);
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
    assert!(index.indexed("Music\\0.mp3").is_some());
    assert!(index.indexed("Music (2)\\1.mp3").is_some());
    assert!(index.indexed("Music (2) (2)\\2.mp3").is_some());
}

#[test]
fn a_slow_old_scan_cannot_restore_a_removed_folder() {
    let (dir, index) = fixture();
    let older = index.ticket();
    let newer = index.ticket();
    index.rescan_as(newer, &[]);
    let counts = index.rescan_as(older, &[dir.path().join("Music")]);
    assert_eq!(counts.files, 0);
    assert!(index.indexed("Music\\top.txt").is_none());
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
    let (mut file, _, size) = index
        .open("Music\\linked.flac")
        .expect("hard link rejected");
    assert_eq!(size, 5);
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut buf).unwrap();
    assert_eq!(buf, b"audio");
}
