use std::collections::HashMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use risuko_engine::engine::task::{
    without_part_suffix, DownloadFile, DownloadTask, Ed2kKadTaskStatus, MirrorStat, MirrorState,
    PeerInfo, TaskKind, TaskStatus,
};
use serde::Serialize;
use serde_json::{Map, Value};

use super::TaskView;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DetailParts {
    pub files: bool,
    pub peers: bool,
    pub options: bool,
}

impl DetailParts {
    pub const ALL: Self = Self {
        files: true,
        peers: true,
        options: true,
    };
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileView {
    pub index: usize,
    pub path: String,
    pub name: String,
    pub length: u64,
    pub completed: u64,
    pub selected: bool,
    pub failed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorView {
    pub label: String,
    pub uri: String,
    pub state: MirrorState,
    pub completed: u64,
    pub speed: u64,
    pub connections: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentInfo {
    pub hash: Option<String>,
    pub hash_v2: Option<String>,
    pub version: Option<String>,
    pub comment: Option<String>,
    pub created_at: Option<i64>,
    pub piece_length: u32,
    pub pieces: u32,
    pub trackers: Vec<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDetail {
    pub task: TaskView,
    pub files: Option<Vec<FileView>>,
    pub mirrors: Vec<MirrorView>,
    pub torrent: Option<TorrentInfo>,
    pub kad: Option<Ed2kKadTaskStatus>,
    pub peers: Option<Vec<PeerInfo>>,
    pub options: Option<Map<String, Value>>,
    pub download_history: Vec<u64>,
    pub upload_history: Vec<u64>,
    pub pieces: Vec<u8>,
    pub seeding_ms: u64,
}

impl TaskDetail {
    pub fn of(task: &DownloadTask, parts: DetailParts, have: Option<&[u8]>, cells: usize) -> Self {
        let view = TaskView::of(task);
        let has_failed = view.error.is_some();
        let file = |file| FileView::of(file, task.kind, has_failed);
        let files = || task.files.iter().map(file);
        Self {
            files: parts.files.then(|| files().collect()),
            mirrors: mirrors(task),
            torrent: (task.kind == TaskKind::Torrent).then(|| TorrentInfo::of(task)),
            kad: task.ed2k_kad.clone(),
            pieces: piece_percents(task, have, cells),
            task: view,
            peers: None,
            options: parts.options.then(|| task.options.clone()),
            download_history: Vec::new(),
            upload_history: Vec::new(),
            seeding_ms: seeding_ms(task),
        }
    }
}

fn seeding_ms(task: &DownloadTask) -> u64 {
    if task.seeding_since == 0 {
        return task.seeded_ms;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let running = (now.as_millis() as u64).saturating_sub(task.seeding_since);
    task.seeded_ms.saturating_add(running)
}

impl FileView {
    fn of(file: &DownloadFile, kind: TaskKind, task_failed: bool) -> Self {
        let name = Path::new(&file.path).file_name();
        let name = name.map(|name| name.to_string_lossy()).unwrap_or_default();
        // A torrent lists its files by their real names
        let shown = match kind {
            TaskKind::Torrent => &*name,
            _ => without_part_suffix(&name),
        };
        Self {
            index: file.index,
            path: file.path.clone(),
            name: match shown {
                "" => format!("#{}", file.index),
                name => name.to_string(),
            },
            length: file.length,
            completed: file.completed_length,
            selected: file.selected,
            failed: task_failed && file.selected && file.completed_length < file.length,
        }
    }
}

impl TorrentInfo {
    fn of(task: &DownloadTask) -> Self {
        let trackers = task.bt_announce_list.iter().flatten();
        let trackers = trackers.map(|url| url.trim()).filter(|url| !url.is_empty());
        Self {
            hash: task.info_hash.clone(),
            hash_v2: task.info_hash_v2.clone(),
            version: task.meta_version.clone(),
            comment: task
                .bt_comment
                .clone()
                .filter(|text| !text.trim().is_empty()),
            created_at: task.bt_creation_date.filter(|date| *date > 0),
            piece_length: task.piece_length,
            pieces: task.num_pieces,
            trackers: trackers.map(String::from).collect(),
        }
    }
}

fn mirrors(task: &DownloadTask) -> Vec<MirrorView> {
    let live = &task.mirror_progress;
    let mut stats: Vec<MirrorStat> = live.clone();
    if live.is_empty() {
        for link in task.files.first().map_or(&[][..], |file| &file.uris) {
            if !stats.iter().any(|known| known.uri == link.uri) {
                stats.push(MirrorStat {
                    uri: link.uri.clone(),
                    ..Default::default()
                });
            }
        }
    }
    let labels = mirror_labels(&stats);
    let labelled = stats.into_iter().zip(labels);
    labelled
        .map(|(stat, label)| MirrorView {
            label,
            uri: stat.uri,
            state: stat.state,
            completed: stat.completed,
            speed: stat.speed,
            connections: stat.connections,
        })
        .collect()
}

// The host is enough unless several links share it
fn mirror_labels(mirrors: &[MirrorStat]) -> Vec<String> {
    let forms: Vec<[String; 3]> = mirrors
        .iter()
        .map(|mirror| {
            let Ok(url) = risuko_http::Url::parse(&mirror.uri) else {
                return [(); 3].map(|()| mirror.uri.clone());
            };
            let host = url.host_str().unwrap_or_default();
            let host = url
                .port()
                .map_or(host.to_string(), |port| format!("{host}:{port}"));
            let path = format!("{host}{}", url.path());
            let query = url.query().filter(|query| !query.is_empty());
            let full = query.map_or(path.clone(), |query| format!("{path}?{query}"));
            [host, path, full]
        })
        .collect();
    let mut uses: HashMap<&str, usize> = HashMap::new();
    for [host, path, _] in &forms {
        *uses.entry(host).or_default() += 1;
        if path != host {
            *uses.entry(path).or_default() += 1;
        }
    }
    let label = |[host, path, full]: &[String; 3]| {
        let is_unique = |text: &&String| uses.get(text.as_str()) == Some(&1);
        [host, path]
            .into_iter()
            .find(is_unique)
            .unwrap_or(full)
            .clone()
    };
    forms.iter().map(label).collect()
}

fn percent(completed: u64, total: u64) -> u8 {
    match total {
        0 => 0,
        _ => (completed as f64 / total as f64 * 100.0).clamp(0.0, 100.0) as u8,
    }
}

fn piece_percents(task: &DownloadTask, have: Option<&[u8]>, cells: usize) -> Vec<u8> {
    if task.kind != TaskKind::Torrent {
        let chunks = &task.chunk_progress;
        let shown = chunks.iter().filter(|_| chunks.len() > 1);
        return shown
            .map(|chunk| percent(chunk.completed, chunk.total))
            .collect();
    }
    let has_all_bytes = task.total_length > 0 && task.completed_length >= task.total_length;
    if task.status == TaskStatus::Complete || has_all_bytes {
        return vec![100; cells];
    }
    let pieces = task.num_pieces as usize;
    let cells = cells.min(pieces);
    let has = |piece: usize| {
        let byte = have.and_then(|bits| bits.get(piece / 8)).copied();
        byte.unwrap_or(0) & (0x80 >> (piece % 8)) != 0
    };
    (0..cells)
        .map(|cell| {
            let covered = cell * pieces / cells..(cell + 1) * pieces / cells;
            let total = covered.len() as u64;
            percent(covered.filter(|piece| has(*piece)).count() as u64, total)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use risuko_engine::engine::task::ChunkProgress;

    #[test]
    fn mirrors_are_told_apart_by_as_little_as_possible() {
        let labels = |uris: &[&str]| {
            let mirror = |uri: &&str| MirrorStat {
                uri: uri.to_string(),
                ..Default::default()
            };
            mirror_labels(&uris.iter().map(mirror).collect::<Vec<_>>())
        };
        assert_eq!(
            labels(&["https://a.org/f", "https://b.org:8443/f", "not a link"]),
            ["a.org", "b.org:8443", "not a link"]
        );
        assert_eq!(
            labels(&[
                "https://a.org/1/f",
                "https://a.org/2/f?x=1",
                "https://b.org/f"
            ]),
            ["a.org/1/f", "a.org/2/f", "b.org"]
        );
        assert_eq!(
            labels(&[
                "https://a.org/f?m=1",
                "https://a.org/f?m=2",
                "https://a.org/f"
            ]),
            ["a.org/f?m=1", "a.org/f?m=2", "a.org/f"]
        );
    }

    #[test]
    fn pieces_are_summed_up_per_cell() {
        let torrent = DownloadTask {
            kind: TaskKind::Torrent,
            status: TaskStatus::Active,
            total_length: 10,
            num_pieces: 10,
            ..Default::default()
        };
        let have = [0b1110_0000, 0b0100_0000];
        assert_eq!(piece_percents(&torrent, Some(&have), 2), [60, 20]);
        assert_eq!(piece_percents(&torrent, None, 32), [0; 10]);
        let whole = DownloadTask {
            completed_length: 10,
            ..torrent
        };
        assert_eq!(piece_percents(&whole, None, 3), [100; 3]);

        let chunk = |completed| ChunkProgress {
            completed,
            total: 8,
        };
        let mut http = DownloadTask {
            chunk_progress: vec![chunk(2), chunk(8)],
            ..Default::default()
        };
        assert_eq!(piece_percents(&http, None, 32), [25, 100]);
        http.chunk_progress.pop();
        assert!(piece_percents(&http, None, 32).is_empty());
    }

    #[test]
    fn files_that_failed_are_marked_and_named_without_the_part_suffix() {
        let file = |path: &str, completed_length, selected| DownloadFile {
            index: 1,
            path: path.into(),
            length: 10,
            completed_length,
            selected,
            uris: Vec::new(),
        };
        let task = DownloadTask {
            kind: TaskKind::Metalink,
            status: TaskStatus::Paused,
            error_code: Some("2".into()),
            files: vec![
                file("/d/a.bin.part", 4, true),
                file("/d/b.bin", 10, true),
                file("", 0, false),
            ],
            ..Default::default()
        };
        let detail = TaskDetail::of(&task, DetailParts::ALL, None, 32);
        let files = detail.files.unwrap();
        let shown: Vec<_> = files.iter().map(|f| (f.name.as_str(), f.failed)).collect();
        assert_eq!(shown, [("a.bin", true), ("b.bin", false), ("#1", false)]);
    }
}
