use super::*;

const DIR: &str = "/dl";

fn seg(url: &str) -> Segment {
    Segment {
        url: url.to_string(),
        byte_range: None,
        key: None,
    }
}

fn folder_of(task_uri: &str, media_url: &str, urls: &[&str]) -> PathBuf {
    let segments: Vec<Segment> = urls.iter().map(|url| seg(url)).collect();
    let playlist = Identity {
        task_uri,
        media_url,
        bandwidth: 0,
        segments: &segments,
        media_sequence: 0,
    };
    folder(Path::new(DIR), "g1", "video.ts", &playlist)
}

#[test]
fn a_folder_keeps_the_name_released_versions_gave_it() {
    let url = "https://e.com/p.m3u8";
    let folder = folder_of(url, url, &["https://e.com/1.ts"]);
    assert_eq!(
        folder.file_name().unwrap(),
        ".m3u8_video.ts_g1_f49947333fd42eb5"
    );
    assert_ne!(folder, folder_of(url, url, &["https://e.com/2.ts"]));
}

#[test]
fn only_tokens_are_left_out_of_the_playlist_identity() {
    let task = "https://e.com/p.m3u8?video=1";
    let first = ["https://a.example/0.ts?t=1", "https://a.example/1.ts?t=1"];
    let again = ["https://b.example/0.ts?t=2", "https://b.example/1.ts?t=2"];
    assert_eq!(folder_of(task, task, &first), folder_of(task, task, &again));
    let other_task = "https://e.com/p.m3u8?video=2";
    assert_ne!(
        folder_of(task, task, &first),
        folder_of(other_task, task, &first)
    );
    let numbered = |n| {
        [
            format!("https://e.com/get?n={n}"),
            "https://e.com/get?n=9".into(),
        ]
    };
    let by_number = |n| folder_of(task, task, &numbered(n).each_ref().map(String::as_str));
    assert_ne!(by_number(0), by_number(1));
}

#[test]
fn a_folder_named_after_the_full_urls_is_still_used() {
    let root = tempfile::tempdir().unwrap();
    let url = "https://e.com/p.m3u8";
    let segments = [seg("https://e.com/0.ts?sig=stable")];
    let old = root.path().join(name("g1", "v.ts", url, &segments, 0));
    let playlist = Identity {
        task_uri: url,
        media_url: url,
        bandwidth: 0,
        segments: &segments,
        media_sequence: 0,
    };
    assert_ne!(folder(root.path(), "g1", "v.ts", &playlist), old);
    std::fs::create_dir(&old).unwrap();
    assert_eq!(folder(root.path(), "g1", "v.ts", &playlist), old);
}

#[test]
fn a_task_removes_only_its_own_folders() {
    let root = tempfile::tempdir().unwrap();
    let gid = "0123456789abcdef";
    let long = format!("{}.ts", "字".repeat(100));
    let own = [
        name(gid, &long, "https://e.com/p.m3u8", &[], 0),
        format!(".m3u8_video.ts_{gid}_00000000000000ab"),
    ];
    assert!(own[0].len() <= MAX_NAME_BYTES);
    let others = [
        ".m3u8_video.ts_fedcba9876543210_00000000000000ab".to_string(),
        format!(".m3u8_video.ts_{gid}_not-a-hash-value"),
        format!("video.ts_{gid}_00000000000000ab"),
    ];
    for name in own.iter().chain(&others) {
        std::fs::create_dir(root.path().join(name)).unwrap();
    }
    remove_folders(root.path(), &[gid.to_string()]);
    assert!(own.iter().all(|name| !root.path().join(name).exists()));
    assert!(others.iter().all(|name| root.path().join(name).exists()));
}

#[test]
fn only_listed_segments_of_a_released_download_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let has = |name: &str| dir.path().join(name).exists();
    for name in ["seg_000000.ts", "seg_000001.ts"] {
        std::fs::write(dir.path().join(name), b"x").unwrap();
    }
    adopt_progress_file(dir.path(), 2).unwrap();
    assert!(has("seg_000000.ts") && has("seg_000001.ts"));

    std::fs::write(dir.path().join(PROGRESS_FILE), "1\n").unwrap();
    adopt_progress_file(dir.path(), 2).unwrap();
    assert!(!has("seg_000000.ts") && has("seg_000001.ts") && !has(PROGRESS_FILE));
}
