use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use super::parser::Segment;
use crate::engine::util::safe_filename;

const PREFIX: &str = ".m3u8_";
const HASH_LEN: usize = 16;
const MAX_NAME_BYTES: usize = 255;

pub(super) struct Playlist<'a> {
    pub task_uri: &'a str,
    pub media_url: &'a str,
    pub bandwidth: u64,
    pub segments: &'a [Segment],
    pub media_sequence: u64,
}

pub(super) fn folder(dir: &Path, gid: &str, filename: &str, playlist: &Playlist) -> PathBuf {
    let named_in_full = dir.join(name(
        gid,
        filename,
        playlist.media_url,
        playlist.segments,
        playlist.media_sequence,
    ));
    match without_tokens(playlist) {
        // a partial download already named after the full URLs keeps that name
        Some((url, segments)) if !named_in_full.is_dir() => dir.join(name(
            gid,
            filename,
            &url,
            &segments,
            playlist.media_sequence,
        )),
        _ => named_in_full,
    }
}

pub(crate) fn remove_folders(dir: &Path, gids: &[String]) {
    let owned: Vec<String> = gids.iter().map(|gid| format!("_{}_", plain(gid))).collect();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((name, hash)) = name
            .to_str()
            .and_then(|name| name.split_at_checked(name.len().checked_sub(HASH_LEN)?))
        else {
            continue;
        };
        let is_owned = name.starts_with(PREFIX)
            && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            && owned.iter().any(|end| name.ends_with(end));
        if is_owned && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            if let Err(error) = std::fs::remove_dir_all(entry.path()) {
                tracing::warn!(
                    "[m3u8] Failed to remove {}: {error}",
                    entry.path().display()
                );
            }
        }
    }
}

fn name(
    gid: &str,
    filename: &str,
    playlist_url: &str,
    segments: &[Segment],
    media_sequence: u64,
) -> String {
    let gid = plain(gid);
    let taken = PREFIX.len() + 1 + gid.len() + 1 + HASH_LEN;
    let file = risuko_util::truncate_filename(
        &safe_filename(filename, "download"),
        MAX_NAME_BYTES.saturating_sub(taken),
    );
    let hash = playlist_hash(playlist_url, segments, media_sequence);
    format!("{PREFIX}{file}_{gid}_{hash:016x}")
}

fn plain(gid: &str) -> String {
    gid.chars().filter(char::is_ascii_alphanumeric).collect()
}

fn playlist_hash(playlist_url: &str, segments: &[Segment], media_sequence: u64) -> u64 {
    let mut hasher = DefaultHasher::new();
    playlist_url.hash(&mut hasher);
    media_sequence.hash(&mut hasher);
    for segment in segments {
        segment.url.hash(&mut hasher);
        if let Some(range) = &segment.byte_range {
            range.offset.hash(&mut hasher);
            range.length.hash(&mut hasher);
        }
    }
    hasher.finish()
}

pub(super) fn url_path(url: &str) -> String {
    url::Url::parse(url).map_or_else(|_| url.to_string(), |parsed| parsed.path().to_string())
}

fn without_tokens(playlist: &Playlist) -> Option<(String, Vec<Segment>)> {
    let has_query = |url: &str| url::Url::parse(url).is_ok_and(|url| url.query().is_some());
    let is_query_from_server =
        playlist.media_url != playlist.task_uri && has_query(playlist.media_url);
    if !is_query_from_server && !playlist.segments.iter().any(|part| has_query(&part.url)) {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    let mut bare = playlist.segments.to_vec();
    for segment in &mut bare {
        segment.url = url_path(&segment.url);
        let range = segment.byte_range.as_ref().map(|r| (r.offset, r.length));
        if !seen.insert((segment.url.clone(), range)) {
            return None;
        }
    }
    let url = format!(
        "{}\n{}\n{}",
        playlist.task_uri,
        playlist.bandwidth,
        url_path(playlist.media_url)
    );
    Some((url, bare))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIR: &str = "/dl";

    fn seg(url: &str) -> Segment {
        Segment {
            url: url.to_string(),
            byte_range: None,
            encryption: None,
        }
    }

    fn folder_of(task_uri: &str, media_url: &str, urls: &[&str]) -> PathBuf {
        let segments: Vec<Segment> = urls.iter().map(|url| seg(url)).collect();
        let playlist = Playlist {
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
        let playlist = Playlist {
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
}
