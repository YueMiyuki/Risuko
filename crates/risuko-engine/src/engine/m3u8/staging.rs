use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::parser::Segment;
use crate::engine::util::safe_filename;

const PREFIX: &str = ".m3u8_";
const HASH_LEN: usize = 16;
const MAX_NAME_BYTES: usize = 255;
const PROGRESS_FILE: &str = ".m3u8.progress";

pub(super) struct Identity<'a> {
    pub task_uri: &'a str,
    pub media_url: &'a str,
    pub bandwidth: u64,
    pub segments: &'a [Segment],
    pub media_sequence: u64,
}

pub(super) fn folder(dir: &Path, gid: &str, filename: &str, playlist: &Identity) -> PathBuf {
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

// Next to the segments of the video. Another audio track gets another name and starts from zero
pub(super) fn audio_folder(video: &Path, playlist: &Identity) -> PathBuf {
    let hash = match without_tokens(playlist) {
        Some((url, segments)) => playlist_hash(&url, &segments, playlist.media_sequence),
        None => playlist_hash(
            playlist.media_url,
            playlist.segments,
            playlist.media_sequence,
        ),
    };
    video.join(format!("audio_{hash:016x}"))
}

// 2.1.0 wrote plain segments in place and listed the finished ones, so the rest are not whole
pub(super) fn adopt_progress_file(folder: &Path, segments: usize) -> Result<(), String> {
    let record = folder.join(PROGRESS_FILE);
    let failed = |e: std::io::Error| format!("Failed to read the segment folder: {e}");
    let listed = match std::fs::read_to_string(&record) {
        Ok(listed) => listed,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(failed(e)),
    };
    let finished: HashSet<usize> = listed
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect();
    for index in (0..segments).filter(|index| !finished.contains(index)) {
        match std::fs::remove_file(folder.join(format!("seg_{index:06}.ts"))) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(failed(e)),
            _ => {}
        }
    }
    std::fs::remove_file(&record).map_err(failed)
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

fn without_tokens(playlist: &Identity) -> Option<(String, Vec<Segment>)> {
    let has_query = |url: &str| url::Url::parse(url).is_ok_and(|url| url.query().is_some());
    let is_query_from_server =
        playlist.media_url != playlist.task_uri && has_query(playlist.media_url);
    if !is_query_from_server && !playlist.segments.iter().any(|part| has_query(&part.url)) {
        return None;
    }
    let mut seen = HashSet::new();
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
mod tests;
