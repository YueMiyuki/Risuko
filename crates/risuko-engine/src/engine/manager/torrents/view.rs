use super::*;

#[derive(Clone, Copy)]
pub(crate) struct TorrentUploadBase {
    torrent_id: usize,
    base: u64,
    last: u64,
}

pub(super) fn upload_total(base: &mut u64, last: &mut u64, counter: u64) -> u64 {
    if counter < *last {
        *base = base.saturating_add(*last);
    }
    *last = counter;
    base.saturating_add(counter)
}

pub(crate) fn sync_torrent_metadata(task: &mut DownloadTask, stats: &torrent::TorrentStats) {
    let meta = &stats.meta;
    task.piece_length = meta.info.piece_length;
    task.num_pieces = meta.info.piece_count();
    if task.bt_comment.is_none() {
        task.bt_comment.clone_from(&meta.comment);
    }
    task.bt_creation_date = task.bt_creation_date.or(meta.creation_date);
    if task.bt_announce_list.is_empty() {
        task.bt_announce_list = torrent::announce_list(meta);
    }
    if task.bt_name.is_none() {
        task.bt_name = Some(meta.info.name.clone());
    }
    sync_listed_files(task, stats);
}

fn sync_listed_files(task: &mut DownloadTask, stats: &torrent::TorrentStats) {
    let (base_dir, file_details) = (&stats.root_dir, &stats.file_details);
    let select_file = task.options.get("select-file").and_then(Value::as_str);
    let signature = torrent_files_signature(base_dir, select_file, file_details.len());
    // The paths are built once, then only the progress changes
    let cached = task
        .bt_files_cache
        .filter(|(built, _)| *built == signature)
        .filter(|_| task.files.len() == file_details.len());
    let (total, completed, has_selection) = match cached {
        Some((_, has_selection)) => {
            let progress = &stats.file_progress;
            let (total, completed) =
                refresh_torrent_file_progress(&mut task.files, file_details, progress);
            (total, completed, has_selection)
        }
        None => {
            let selected = select_file
                .and_then(torrent::parse_select_file)
                .and_then(|indices| torrent::selection_within(indices, file_details.len()));
            let (total, completed) = sync_torrent_files(
                &mut task.files,
                file_details,
                &stats.file_progress,
                base_dir,
                selected.as_ref(),
            );
            task.bt_files_cache = Some((signature, selected.is_some()));
            (total, completed, selected.is_some())
        }
    };
    if has_selection {
        task.total_length = total;
        task.completed_length = completed;
    }
}

pub(crate) fn describe_new_torrent(task: &mut DownloadTask, stats: Option<torrent::TorrentStats>) {
    if let Some(stats) = stats.filter(|_| task.files.is_empty()) {
        task.total_length = stats.total_bytes;
        sync_torrent_metadata(task, &stats);
    }
}

pub(super) fn torrent_files_signature(
    base_dir: &str,
    select_file: Option<&str>,
    file_count: usize,
) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    base_dir.hash(&mut h);
    select_file.hash(&mut h);
    file_count.hash(&mut h);
    h.finish()
}

pub(super) fn refresh_torrent_file_progress(
    target: &mut [DownloadFile],
    file_details: &[torrent::TorrentFileInfo],
    file_progress: &[u64],
) -> (u64, u64) {
    let mut selected_total = 0;
    let mut selected_completed = 0;
    for (f, fd) in target.iter_mut().zip(file_details) {
        let completed = file_progress.get(fd.torrent_index).copied().unwrap_or(0);
        f.completed_length = completed;
        if f.selected {
            selected_total += fd.length;
            selected_completed += completed;
        }
    }
    (selected_total, selected_completed)
}

pub(super) fn sync_torrent_files(
    target: &mut Vec<DownloadFile>,
    file_details: &[torrent::TorrentFileInfo],
    file_progress: &[u64],
    base_dir: &str,
    selected_indices: Option<&std::collections::HashSet<usize>>,
) -> (u64, u64) {
    let mut selected_total = 0;
    let mut selected_completed = 0;
    *target = file_details
        .iter()
        .map(|fd| {
            let completed = file_progress.get(fd.torrent_index).copied().unwrap_or(0);
            let is_selected = selected_indices.is_none_or(|set| set.contains(&fd.index));
            if is_selected {
                selected_total += fd.length;
                selected_completed += completed;
            }
            DownloadFile {
                index: fd.index + 1,
                path: format!("{}/{}", base_dir, torrent::disk_path(&fd.path)),
                length: fd.length,
                completed_length: completed,
                selected: is_selected,
                uris: Vec::new(),
            }
        })
        .collect();

    (selected_total, selected_completed)
}

impl TaskManager {
    pub(crate) fn torrent_upload_total(
        &self,
        task: &DownloadTask,
        torrent_id: usize,
        counter: u64,
    ) -> u64 {
        let fresh = TorrentUploadBase {
            torrent_id,
            base: task.upload_length,
            last: 0,
        };
        let mut bases = self.torrent_upload_bases.lock();
        let entry = bases.entry(task.gid.clone()).or_insert(fresh);
        if entry.torrent_id != torrent_id {
            *entry = fresh;
        }
        upload_total(&mut entry.base, &mut entry.last, counter)
    }
}
