use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use risuko_bt::bencode;
use risuko_bt::core::MetaVersion;
use risuko_bt::create::{
    create_torrent as build_torrent, plan, throttled, CreateError, CreateOptions, FileStamp,
    MAX_PIECE_LENGTH, MIN_PIECE_LENGTH,
};
use risuko_engine::engine::{self, CHUNK_META_SUFFIX, RESUME_META_SUFFIX};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const TEMP_DOWNLOAD_SUFFIX: &str = ".part";
const TRASH_CHUNK: usize = 200;
const MAX_TORRENT_PREVIEW_FILES: usize = 2_000;
const MAX_TORRENT_PREVIEW_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_TORRENT_FILE_BYTES: u64 = 16 * 1024 * 1024;
const DEFAULT_TORRENT_PREVIEW_PAGE_SIZE: usize = 300;
const MAX_TORRENT_PREVIEW_PAGE_SIZE: usize = 2_000;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedTorrentFile {
    pub path: String,
    pub length: i64,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedTorrentItem {
    pub path: String,
    pub length: i64,
    pub name: String,
    #[serde(rename = "type")]
    pub item_type: String,
    pub has_children: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub select_ranges: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedTorrentPayload {
    pub files: Vec<ResolvedTorrentFile>,
    pub items: Vec<ResolvedTorrentItem>,
    pub file_count: usize,
    pub items_total: usize,
    pub next_offset: usize,
    pub preview_disabled: bool,
    pub preview_reason: String,
}

fn deserialize_meta_version<'de, D>(deserializer: D) -> Result<MetaVersion, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    MetaVersion::from_name(&raw)
        .ok_or_else(|| serde::de::Error::unknown_variant(&raw, &["v1", "v2", "hybrid"]))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTorrentRequest {
    pub path: String,
    pub output_dir: String,
    #[serde(deserialize_with = "deserialize_meta_version")]
    pub version: MetaVersion,
    pub piece_length: Option<u32>,
    #[serde(default)]
    pub trackers: Vec<Vec<String>>,
    #[serde(default)]
    pub web_seeds: Vec<String>,
    pub comment: Option<String>,
    pub source: Option<String>,
    #[serde(default)]
    pub private: bool,
    #[serde(default)]
    pub seed: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTorrentProgress {
    pub hashed: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentSourceInfo {
    pub total_length: u64,
    pub auto_piece_length: u32,
    pub hybrid_padding: BTreeMap<u32, u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTorrentResult {
    pub output: String,
    pub name: String,
    pub info_hash: Option<String>,
    pub info_hash_v2: Option<String>,
    pub magnet: String,
    pub piece_length: u32,
    pub total_length: u64,
    pub file_count: usize,
    pub gid: Option<String>,
    pub seed_error: Option<String>,
}

#[derive(Default)]
pub struct TorrentCreateState {
    jobs: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

impl TorrentCreateState {
    pub fn cancel(&self, id: &str) {
        if let Ok(mut jobs) = self.jobs.lock() {
            jobs.entry(id.to_string())
                .or_default()
                .store(true, Ordering::Relaxed);
        }
    }

    pub async fn create_torrent<F>(
        &self,
        id: String,
        request: CreateTorrentRequest,
        on_progress: F,
    ) -> Result<CreateTorrentResult, String>
    where
        F: Fn(CreateTorrentProgress) + Send + Sync + 'static,
    {
        let cancel = self
            .jobs
            .lock()
            .map_err(|e| e.to_string())?
            .entry(id.clone())
            .or_default()
            .clone();
        let result = create_and_seed(request, on_progress, &cancel).await;
        if let Ok(mut jobs) = self.jobs.lock() {
            jobs.remove(&id);
        }
        result
    }
}

async fn create_and_seed<F>(
    request: CreateTorrentRequest,
    on_progress: F,
    cancel: &Arc<AtomicBool>,
) -> Result<CreateTorrentResult, String>
where
    F: Fn(CreateTorrentProgress) + Send + Sync + 'static,
{
    let source = PathBuf::from(&request.path);
    let output_dir = PathBuf::from(request.output_dir.trim());
    if !output_dir.is_dir() {
        return Err(format!("{} is not a folder", output_dir.display()));
    }
    let exclude = std::fs::canonicalize(&source)
        .ok()
        .and_then(|path| Some(earlier_outputs(&output_dir, path.file_name()?.to_str()?)))
        .unwrap_or_default();
    let opts = CreateOptions {
        version: request.version,
        piece_length: request.piece_length,
        trackers: request.trackers,
        web_seeds: request.web_seeds,
        comment: request.comment,
        source: request.source,
        private: request.private,
        exclude,
        ..Default::default()
    };

    let hashing = tokio::task::spawn_blocking({
        let cancel = cancel.clone();
        move || {
            build_torrent(
                &source,
                &opts,
                throttled(PROGRESS_INTERVAL, move |hashed, total| {
                    on_progress(CreateTorrentProgress { hashed, total });
                }),
                &cancel,
            )
        }
    })
    .await;
    let created = match hashing.map_err(|e| e.to_string())? {
        Ok(_) if cancel.load(Ordering::Relaxed) => {
            return Err("task.create-torrent-cancelled".to_string())
        }
        Ok(created) => created,
        Err(CreateError::Cancelled) => return Err("task.create-torrent-cancelled".to_string()),
        Err(e) => return Err(e.to_string()),
    };

    let output = unique_output(&output_dir, &created.name);
    tokio::fs::write(&output, &created.bytes)
        .await
        .map_err(|e| format!("{}: {e}", output.display()))?;

    let (gid, seed_error) = if request.seed {
        match seed_in_place(&created.seed_dir, created.bytes, created.stamps).await {
            Ok(gid) => (Some(gid), None),
            Err(e) => (None, Some(e)),
        }
    } else {
        (None, None)
    };

    Ok(CreateTorrentResult {
        output: output.to_string_lossy().into_owned(),
        name: created.name,
        info_hash: created.info_hash_v1.map(|h| h.to_hex()),
        info_hash_v2: created.info_hash_v2.map(|h| h.to_hex()),
        magnet: created.magnet,
        piece_length: created.piece_length,
        total_length: created.total_length,
        file_count: created.file_count,
        gid,
        seed_error,
    })
}

pub async fn inspect_torrent_source(path: String) -> Result<TorrentSourceInfo, String> {
    let planned =
        tokio::task::spawn_blocking(move || plan(Path::new(&path), &CreateOptions::default()))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
    let hybrid_padding = std::iter::successors(Some(MIN_PIECE_LENGTH), |len| len.checked_mul(2))
        .take_while(|len| *len <= MAX_PIECE_LENGTH)
        .map(|len| (len, planned.hybrid_padding_with(len)))
        .collect();
    Ok(TorrentSourceInfo {
        total_length: planned.total_length,
        auto_piece_length: planned.piece_length,
        hybrid_padding,
    })
}

async fn seed_in_place(
    dir: &Path,
    torrent: Vec<u8>,
    stamps: Vec<FileStamp>,
) -> Result<String, String> {
    let manager = engine::get_manager().await.ok_or("Engine not running")?;
    let gid = manager
        .seed_created_torrent(torrent, &dir.to_string_lossy(), stamps)
        .await?;
    let status = manager
        .tell_status(&gid, &["status".into(), "errorMessage".into()])
        .await?;
    match status["status"].as_str() {
        Some("error") => Err(status["errorMessage"]
            .as_str()
            .unwrap_or("error")
            .to_string()),
        _ => {
            let _ = manager.save_session().await;
            Ok(gid)
        }
    }
}

fn output_names<'a>(dir: &'a Path, name: &'a str) -> impl Iterator<Item = PathBuf> + 'a {
    std::iter::once(format!("{name}.torrent"))
        .chain((1..).map(move |n| format!("{name} ({n}).torrent")))
        .map(move |file| dir.join(file))
}

fn earlier_outputs(dir: &Path, name: &str) -> Vec<PathBuf> {
    output_names(dir, name)
        .take_while(|path| path.exists())
        .collect()
}

fn unique_output(dir: &Path, name: &str) -> PathBuf {
    output_names(dir, name)
        .find(|path| !path.exists())
        .unwrap_or_else(|| dir.join(format!("{name}.torrent")))
}

pub fn strip_temp_download_suffix(name: &str) -> Option<String> {
    if name.len() <= TEMP_DOWNLOAD_SUFFIX.len() {
        return None;
    }
    if !name.to_ascii_lowercase().ends_with(TEMP_DOWNLOAD_SUFFIX) {
        return None;
    }
    Some(name[..name.len() - TEMP_DOWNLOAD_SUFFIX.len()].to_string())
}

pub fn rename_part_file(from_path: &str) -> Result<Option<String>, String> {
    let from = PathBuf::from(from_path.trim());
    if !from.is_absolute() {
        return Err("Path must be absolute".to_string());
    }
    let from_name = from
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or("Invalid source path")?;
    let Some(target_name) = strip_temp_download_suffix(from_name) else {
        return Ok(None);
    };
    let to = from.with_file_name(&target_name);
    if !from.exists() {
        if to.exists() {
            return Ok(Some(to.to_string_lossy().into_owned()));
        }
        return Ok(None);
    }
    std::fs::rename(&from, &to).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(format!("{from_path}{CHUNK_META_SUFFIX}"));
    let _ = std::fs::remove_file(format!("{from_path}{RESUME_META_SUFFIX}"));
    Ok(Some(to.to_string_lossy().into_owned()))
}

pub(crate) fn remove_paths(paths: &[PathBuf]) -> Result<(), String> {
    #[cfg(not(target_os = "android"))]
    {
        trash::delete_all(paths).map_err(|e| e.to_string())?;
    }
    #[cfg(target_os = "android")]
    {
        for p in paths {
            if p.is_dir() {
                std::fs::remove_dir_all(p).map_err(|e| e.to_string())?;
            } else {
                std::fs::remove_file(p).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

pub fn remove_download_sidecars(path: &str) {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return;
    }
    let clean = strip_temp_download_suffix(trimmed).unwrap_or_else(|| trimmed.to_string());
    let part = format!("{clean}{TEMP_DOWNLOAD_SUFFIX}");
    let candidates = [
        format!("{part}{CHUNK_META_SUFFIX}"),
        format!("{part}{RESUME_META_SUFFIX}"),
        format!("{part}.ytdl"),
        format!("{clean}{CHUNK_META_SUFFIX}"),
        format!("{clean}{RESUME_META_SUFFIX}"),
        format!("{clean}.ytdl"),
    ];
    for delay_ms in [0u64, 250, 1000] {
        if delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
        let mut any_remaining = false;
        for candidate in &candidates {
            let p = Path::new(candidate);
            if p.exists() && std::fs::remove_file(p).is_err() {
                any_remaining = true;
            }
        }
        if !any_remaining {
            break;
        }
    }
}

fn remove_paths_in_chunks<'a>(
    wanted: impl IntoIterator<Item = &'a PathBuf>,
    is_busy: &impl Fn(&Path) -> bool,
    remove: &mut impl FnMut(&[PathBuf]) -> Result<(), String>,
) -> (HashSet<PathBuf>, HashSet<PathBuf>, HashMap<PathBuf, String>) {
    let mut removed = HashSet::new();
    let mut kept_busy = HashSet::new();
    let mut failed = HashMap::new();
    let mut wanted = wanted.into_iter();
    loop {
        let batch: Vec<PathBuf> = wanted
            .by_ref()
            .filter(|&path| {
                if is_busy(path) {
                    kept_busy.insert(path.clone());
                    return false;
                }
                path.exists()
            })
            .take(TRASH_CHUNK)
            .cloned()
            .collect();
        if batch.is_empty() {
            break;
        }
        if remove(&batch).is_ok() {
            removed.extend(batch);
            continue;
        }
        for path in batch {
            if is_busy(&path) {
                kept_busy.insert(path);
                continue;
            }
            match path.exists().then(|| remove(std::slice::from_ref(&path))) {
                Some(Err(e)) => {
                    failed.insert(path, e);
                }
                _ => {
                    removed.insert(path);
                }
            }
        }
    }
    (removed, kept_busy, failed)
}

pub(crate) fn trash_exact_paths(
    paths: &[&str],
    is_busy: impl Fn(&Path) -> bool,
    mut remove: impl FnMut(&[PathBuf]) -> Result<(), String>,
) -> Vec<Result<bool, String>> {
    let exact: Vec<Option<PathBuf>> = paths
        .iter()
        .map(|path| {
            let trimmed = path.trim();
            (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
        })
        .collect();
    let mut seen = HashSet::new();
    let wanted: Vec<&PathBuf> = exact
        .iter()
        .flatten()
        .filter(|path| seen.insert(*path))
        .collect();
    let (removed, _, failed) = remove_paths_in_chunks(wanted, &is_busy, &mut remove);
    exact
        .iter()
        .map(|path| {
            let Some(path) = path else {
                return Ok(false);
            };
            if let Some(e) = failed.get(path) {
                return Err(e.clone());
            }
            Ok(removed.contains(path))
        })
        .collect()
}

pub(crate) fn trash_task_files(
    targets: &[(&str, bool)],
    is_part_busy: impl Fn(&Path) -> bool,
    mut remove: impl FnMut(&[PathBuf]) -> Result<(), String>,
) -> Vec<Result<bool, String>> {
    let paths: Vec<Option<(Option<PathBuf>, PathBuf)>> = targets
        .iter()
        .map(|&(path, allow_clean_file)| {
            let trimmed = path.trim();
            if trimmed.is_empty() {
                return None;
            }
            let clean = strip_temp_download_suffix(trimmed).unwrap_or_else(|| trimmed.to_string());
            let part = PathBuf::from(format!("{clean}{TEMP_DOWNLOAD_SUFFIX}"));
            Some((allow_clean_file.then(|| PathBuf::from(clean)), part))
        })
        .collect();

    let mut seen = HashSet::new();
    let wanted: Vec<&PathBuf> = paths
        .iter()
        .flatten()
        .flat_map(|(clean, part)| clean.iter().chain([part]))
        .filter(|path| seen.insert(*path))
        .collect();
    let (removed, kept_busy, failed) = remove_paths_in_chunks(wanted, &is_part_busy, &mut remove);

    targets
        .iter()
        .zip(&paths)
        .map(|(&(path, _), pair)| {
            let Some((clean, part)) = pair else {
                return Ok(false);
            };
            let mut own = clean.iter().chain([part]);
            if let Some(e) = own.clone().find_map(|p| failed.get(p)) {
                return Err(e.clone());
            }
            if !kept_busy.contains(part) && !is_part_busy(part) {
                remove_download_sidecars(path.trim());
            }
            Ok(own.any(|p| removed.contains(p)))
        })
        .collect()
}

pub fn prune_empty_dirs(dirs: &[PathBuf]) {
    for dir in dirs {
        let _ = std::fs::remove_dir(dir);
    }
}

fn extract_magnet_btih(uri: &str) -> Option<String> {
    let lower = uri.to_ascii_lowercase();
    let idx = lower.find("urn:btih:")?;
    let rest = &uri[idx + "urn:btih:".len()..];
    let token = rest.split(['&', '#', ' ']).next().unwrap_or("").trim();
    if token.contains('=') {
        return None;
    }
    token.parse::<risuko_bt::Id20>().ok().map(|id| id.to_hex())
}

pub(crate) fn torrent_sidecar_candidates(task: &Value) -> Vec<PathBuf> {
    let mut dirs = BTreeSet::new();
    if let Some(dir) = task.get("dir").and_then(Value::as_str) {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            dirs.insert(PathBuf::from(trimmed));
        }
    }
    let mut hashes = BTreeSet::new();
    for raw_hash in [
        task.get("infoHash").and_then(Value::as_str),
        task.get("bittorrent")
            .and_then(|bt| bt.get("infoHash"))
            .and_then(Value::as_str),
    ]
    .into_iter()
    .flatten()
    {
        let trimmed = raw_hash.trim();
        if !trimmed.is_empty() {
            hashes.insert(trimmed.to_ascii_lowercase());
        }
    }
    if let Some(files) = task.get("files").and_then(Value::as_array) {
        for file in files {
            if let Some(p) = file.get("path").and_then(Value::as_str) {
                if let Some(parent) = Path::new(p.trim()).parent() {
                    if !parent.as_os_str().is_empty() {
                        dirs.insert(parent.to_path_buf());
                    }
                }
            }
            if let Some(uris) = file.get("uris").and_then(Value::as_array) {
                for u in uris {
                    if let Some(uri) = u.get("uri").and_then(Value::as_str) {
                        if let Some(h) = extract_magnet_btih(uri) {
                            hashes.insert(h);
                        }
                    }
                }
            }
        }
    }
    let mut candidates = Vec::new();
    for base in &dirs {
        for hash in &hashes {
            candidates.push(base.join(format!("{hash}.torrent")));
            candidates.push(base.join(format!("[metadata]{hash}.torrent")));
        }
    }
    candidates
}

pub(crate) fn trash_torrent_sidecars(
    candidates: &[PathBuf],
    mut remove: impl FnMut(&[PathBuf]) -> Result<(), String>,
) {
    for delay_ms in [0u64, 250, 500] {
        if delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
        let present: Vec<String> = candidates
            .iter()
            .filter(|c| std::fs::symlink_metadata(c).is_ok_and(|m| m.file_type().is_file()))
            .map(|c| c.to_string_lossy().into_owned())
            .collect();
        let targets: Vec<&str> = present.iter().map(String::as_str).collect();
        if trash_exact_paths(&targets, |_| false, &mut remove)
            .iter()
            .all(Result::is_ok)
        {
            break;
        }
    }
}

pub fn inspect_torrent_metadata(bytes: &[u8], fallback: &str) -> Result<(bool, String), String> {
    if bytes.is_empty() {
        return Err("Torrent payload is empty".to_string());
    }
    let root = bencode::decode(bytes)
        .map_err(|_| "Invalid torrent metadata".to_string())?
        .value;
    let info = root
        .get(b"info")
        .filter(|v| v.as_dict().is_some())
        .ok_or_else(|| "Invalid torrent metadata".to_string())?;
    let is_multi_file = matches!(
        info.get(b"files").and_then(bencode::Value::as_list),
        Some(files) if !files.is_empty()
    ) || matches!(
        v2_only_layout(bytes, info),
        Some(V2OnlyLayout::Multi(entries)) if !entries.is_empty()
    );
    let name = risuko_bt::torrent_name(info)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| fallback.to_string());
    Ok((is_multi_file, name))
}

enum V2OnlyLayout {
    Single(i64),
    Multi(Vec<bencode::Value>),
}

fn v2_only_layout(bytes: &[u8], info: &bencode::Value) -> Option<V2OnlyLayout> {
    if info.get(b"file tree").is_none()
        || info.get(b"files").is_some()
        || info.get(b"length").is_some()
    {
        return None;
    }
    let meta = risuko_bt::parse_torrent(bytes).ok()?;
    let files: Vec<&risuko_bt::TorrentMetaInfo> =
        meta.info.files.iter().filter(|f| !f.padding).collect();
    let to_len = |length: u64| i64::try_from(length).unwrap_or(i64::MAX);
    if meta.info.single_file_mode {
        return Some(V2OnlyLayout::Single(to_len(
            files.iter().map(|f| f.length).sum(),
        )));
    }
    let entries = files
        .iter()
        .map(|file| {
            bencode::Value::Dict(vec![
                (b"length".to_vec(), bencode::Value::Int(to_len(file.length))),
                (
                    b"path".to_vec(),
                    bencode::Value::List(
                        file.path
                            .iter()
                            .map(|part| bencode::Value::Bytes(part.clone().into_bytes()))
                            .collect(),
                    ),
                ),
            ])
        })
        .collect();
    Some(V2OnlyLayout::Multi(entries))
}

fn as_string(value: &bencode::Value) -> String {
    match value {
        bencode::Value::Bytes(bytes) => String::from_utf8_lossy(bytes).to_string(),
        bencode::Value::Int(v) => v.to_string(),
        _ => String::new(),
    }
}

fn normalize_torrent_path(path: &str) -> String {
    path.replace('\\', "/").trim_start_matches('/').to_string()
}

pub fn resolve_torrent_path(
    path: &str,
    force_preview: bool,
    parent_path: Option<&str>,
    offset: usize,
    limit: Option<usize>,
) -> Result<ResolvedTorrentPayload, String> {
    let fs_path = PathBuf::from(path);
    if !fs_path.is_absolute() {
        return Err("Path must be absolute".to_string());
    }
    if !fs_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("torrent"))
    {
        return Err("Only .torrent files can be read".to_string());
    }
    let meta = std::fs::metadata(&fs_path).map_err(|e| e.to_string())?;
    if meta.len() > MAX_TORRENT_FILE_BYTES {
        return Err("Torrent file too large".to_string());
    }
    let bytes = std::fs::read(&fs_path).map_err(|e| e.to_string())?;
    if !force_preview && bytes.len() > MAX_TORRENT_PREVIEW_BYTES {
        return Ok(ResolvedTorrentPayload {
            files: Vec::new(),
            items: Vec::new(),
            file_count: 0,
            items_total: 0,
            next_offset: 0,
            preview_disabled: true,
            preview_reason: "size".to_string(),
        });
    }

    let root = bencode::decode(&bytes)
        .map_err(|_| "Invalid torrent metadata".to_string())?
        .value;
    let info = root
        .get(b"info")
        .filter(|v| v.as_dict().is_some())
        .ok_or_else(|| "Invalid torrent metadata".to_string())?;
    let fallback_name = fs_path
        .file_stem()
        .and_then(|v| v.to_str())
        .unwrap_or("download");
    let root_name = risuko_bt::torrent_name(info)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| fallback_name.to_string());
    let norm_root = normalize_torrent_path(&root_name);

    let v2_layout = v2_only_layout(&bytes, info);
    let owned_v2_entries: Vec<bencode::Value>;
    let raw_files: Vec<&bencode::Value> = match info.get(b"files").and_then(bencode::Value::as_list)
    {
        Some(list) => list
            .iter()
            .filter(|entry| !risuko_bt::is_padding_entry(entry))
            .collect(),
        None => match v2_layout {
            Some(V2OnlyLayout::Multi(entries)) => {
                owned_v2_entries = entries;
                owned_v2_entries.iter().collect()
            }
            Some(V2OnlyLayout::Single(length)) => {
                return Ok(single_file_payload(&norm_root, &root_name, length));
            }
            None => {
                let length = info
                    .get(b"length")
                    .and_then(bencode::Value::as_int)
                    .unwrap_or(0)
                    .max(0);
                return Ok(single_file_payload(&norm_root, &root_name, length));
            }
        },
    };

    let file_count = raw_files.len();
    if !force_preview && file_count > MAX_TORRENT_PREVIEW_FILES {
        return Ok(ResolvedTorrentPayload {
            files: Vec::new(),
            items: Vec::new(),
            file_count,
            items_total: 0,
            next_offset: 0,
            preview_disabled: true,
            preview_reason: "count".to_string(),
        });
    }

    let mut all_segments: Vec<Vec<String>> = raw_files
        .iter()
        .map(|item| {
            risuko_bt::entry_path_list(item)
                .map(|parts| {
                    parts
                        .iter()
                        .map(|p| as_string(p).replace('\\', "_"))
                        .filter(|part| !part.is_empty())
                        .collect()
                })
                .unwrap_or_default()
        })
        .collect();
    risuko_bt::dedupe_paths(&mut all_segments, &[]);

    let files: Vec<ResolvedTorrentFile> = raw_files
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let segs = &all_segments[i];
            let name = segs
                .last()
                .cloned()
                .unwrap_or_else(|| format!("file-{}", i + 1));
            let rel = segs.join("/");
            let full = if norm_root.is_empty() {
                rel
            } else {
                format!("{norm_root}/{rel}")
            };
            let length = item
                .get(b"length")
                .and_then(bencode::Value::as_int)
                .unwrap_or(0)
                .max(0);
            ResolvedTorrentFile {
                path: full,
                length,
                name,
            }
        })
        .collect();

    let parent_segs: Vec<String> = {
        let raw = normalize_torrent_path(parent_path.unwrap_or(""));
        if raw.is_empty() || raw == norm_root {
            Vec::new()
        } else {
            let prefix = format!("{norm_root}/");
            let rel = raw.strip_prefix(&prefix).unwrap_or(&raw);
            rel.split('/')
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        }
    };

    let mut folder_items: BTreeMap<String, ResolvedTorrentItem> = BTreeMap::new();
    let mut file_items: BTreeMap<String, ResolvedTorrentItem> = BTreeMap::new();
    let mut folder_ranges: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();

    for (idx, item) in raw_files.iter().enumerate() {
        let segs = &all_segments[idx];
        if segs.len() <= parent_segs.len()
            || !parent_segs.iter().zip(segs.iter()).all(|(a, b)| a == b)
        {
            continue;
        }
        let rem = &segs[parent_segs.len()..];
        let child = rem[0].clone();
        let mut full_segs = Vec::new();
        if !norm_root.is_empty() {
            full_segs.push(norm_root.clone());
        }
        full_segs.extend(parent_segs.iter().cloned());
        full_segs.push(child.clone());
        let full_path = normalize_torrent_path(&full_segs.join("/"));
        let length = item
            .get(b"length")
            .and_then(bencode::Value::as_int)
            .unwrap_or(0)
            .max(0);
        if rem.len() == 1 {
            file_items
                .entry(full_path.clone())
                .or_insert_with(|| ResolvedTorrentItem {
                    path: full_path,
                    length,
                    name: child,
                    item_type: "file".to_string(),
                    has_children: false,
                    index: Some(idx + 1),
                    select_ranges: None,
                });
        } else {
            let entry =
                folder_items
                    .entry(full_path.clone())
                    .or_insert_with(|| ResolvedTorrentItem {
                        path: full_path.clone(),
                        length: 0,
                        name: child,
                        item_type: "folder".to_string(),
                        has_children: true,
                        index: None,
                        select_ranges: None,
                    });
            entry.length = entry.length.saturating_add(length);
            let ranges = folder_ranges.entry(full_path).or_default();
            let file_num = idx + 1;
            if let Some((_, end)) = ranges.last_mut() {
                if file_num <= end.saturating_add(1) {
                    if file_num > *end {
                        *end = file_num;
                    }
                } else {
                    ranges.push((file_num, file_num));
                }
            } else {
                ranges.push((file_num, file_num));
            }
        }
    }

    let mut folders: Vec<ResolvedTorrentItem> = folder_items
        .into_iter()
        .map(|(p, mut item)| {
            if let Some(ranges) = folder_ranges.get(&p) {
                let encoded = ranges
                    .iter()
                    .map(|(s, e)| {
                        if s == e {
                            s.to_string()
                        } else {
                            format!("{s}-{e}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                if !encoded.is_empty() {
                    item.select_ranges = Some(encoded);
                }
            }
            item
        })
        .collect();
    folders.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
    let mut files_list: Vec<ResolvedTorrentItem> = file_items.into_values().collect();
    files_list.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
    let mut all_items: Vec<ResolvedTorrentItem> = folders.into_iter().chain(files_list).collect();

    let items_total = all_items.len();
    let page_limit = limit
        .unwrap_or(DEFAULT_TORRENT_PREVIEW_PAGE_SIZE)
        .clamp(1, MAX_TORRENT_PREVIEW_PAGE_SIZE);
    let paged: Vec<ResolvedTorrentItem> = if offset >= items_total {
        Vec::new()
    } else {
        all_items
            .drain(offset..(offset + page_limit).min(items_total))
            .collect()
    };
    let next_offset = (offset + paged.len()).min(items_total);

    Ok(ResolvedTorrentPayload {
        files,
        items: paged,
        file_count,
        items_total,
        next_offset,
        preview_disabled: false,
        preview_reason: String::new(),
    })
}

fn single_file_payload(norm_root: &str, name: &str, length: i64) -> ResolvedTorrentPayload {
    ResolvedTorrentPayload {
        files: vec![ResolvedTorrentFile {
            path: norm_root.to_string(),
            length,
            name: name.to_string(),
        }],
        items: vec![ResolvedTorrentItem {
            path: norm_root.to_string(),
            length,
            name: name.to_string(),
            item_type: "file".to_string(),
            has_children: false,
            index: Some(1),
            select_ranges: Some("1".to_string()),
        }],
        file_count: 1,
        items_total: 1,
        next_offset: 1,
        preview_disabled: false,
        preview_reason: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renames_part_file_and_strips_sidecars() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("movie.mkv.part");
        let chunks = dir
            .path()
            .join(format!("movie.mkv.part{CHUNK_META_SUFFIX}"));
        std::fs::write(&part, b"data").unwrap();
        std::fs::write(&chunks, b"meta").unwrap();
        let final_path = rename_part_file(&part.to_string_lossy()).unwrap().unwrap();
        assert_eq!(PathBuf::from(&final_path), dir.path().join("movie.mkv"));
        assert!(dir.path().join("movie.mkv").exists());
        assert!(!chunks.exists());
    }

    fn trash_one(path: &Path, allow_clean_file: bool, busy: impl Fn(&Path) -> bool) -> bool {
        let remove = |paths: &[PathBuf]| {
            for path in paths {
                std::fs::remove_file(path).unwrap();
            }
            Ok(())
        };
        let path = path.to_string_lossy();
        trash_task_files(&[(&path, allow_clean_file)], busy, remove).remove(0) == Ok(true)
    }

    #[test]
    fn trash_removes_part_and_sidecars_from_clean_path() {
        let dir = tempfile::tempdir().unwrap();
        let clean = dir.path().join("video.mp4");
        let part = dir.path().join("video.mp4.part");
        let chunks = dir
            .path()
            .join(format!("video.mp4.part{CHUNK_META_SUFFIX}"));
        let resume = dir
            .path()
            .join(format!("video.mp4.part{RESUME_META_SUFFIX}"));
        std::fs::write(&part, b"partial").unwrap();
        std::fs::write(&chunks, b"chunks").unwrap();
        std::fs::write(&resume, b"resume").unwrap();

        let removed = trash_one(&clean, true, |_| false);
        assert!(removed);
        assert!(!part.exists());
        assert!(!chunks.exists());
        assert!(!resume.exists());
    }

    #[test]
    fn trash_removes_completed_file_and_sidecars_from_part_path() {
        let dir = tempfile::tempdir().unwrap();
        let clean = dir.path().join("archive.zip");
        let part = dir.path().join("archive.zip.part");
        let chunks = dir
            .path()
            .join(format!("archive.zip.part{CHUNK_META_SUFFIX}"));
        let resume = dir
            .path()
            .join(format!("archive.zip.part{RESUME_META_SUFFIX}"));
        std::fs::write(&clean, b"done").unwrap();
        std::fs::write(&chunks, b"stale").unwrap();
        std::fs::write(&resume, b"stale").unwrap();

        let removed = trash_one(&part, true, |_| false);
        assert!(removed);
        assert!(!clean.exists());
        assert!(!chunks.exists());
        assert!(!resume.exists());
    }

    #[test]
    fn incomplete_task_trash_keeps_preexisting_clean_and_claimed_part() {
        let dir = tempfile::tempdir().unwrap();
        let clean = dir.path().join("iso.img");
        let part = dir.path().join("iso.img.part");
        std::fs::write(&clean, b"existing completed file").unwrap();
        std::fs::write(&part, b"active download").unwrap();

        let removed = trash_one(&clean, false, |p| p == part);
        assert!(!removed);
        assert!(clean.exists());
        assert!(part.exists());

        let removed = trash_one(&clean, false, |_| false);
        assert!(removed);
        assert!(clean.exists());
        assert!(!part.exists());
    }

    #[test]
    fn trash_hands_files_over_in_chunks_and_retries_a_failed_chunk_by_path() {
        let dir = tempfile::tempdir().unwrap();
        let files: Vec<String> = (0..450)
            .map(|i| {
                let path = dir.path().join(format!("{i}.bin"));
                std::fs::write(&path, b"data").unwrap();
                path.to_string_lossy().into_owned()
            })
            .collect();
        let sidecar = |i: usize| PathBuf::from(format!("{}{RESUME_META_SUFFIX}", files[i]));
        std::fs::write(sidecar(7), b"resume").unwrap();
        std::fs::write(sidecar(8), b"resume").unwrap();
        let targets: Vec<_> = files.iter().map(|f| (f.as_str(), true)).collect();
        let locked = PathBuf::from(&files[7]);

        let mut calls = Vec::new();
        let results = trash_task_files(
            &targets,
            |_| false,
            |paths| {
                calls.push(paths.len());
                if paths.contains(&locked) {
                    return Err("locked".to_string());
                }
                for path in paths {
                    std::fs::remove_file(path).unwrap();
                }
                Ok(())
            },
        );

        assert_eq!(calls.len(), 1 + 200 + 2);
        assert_eq!(calls[0], 200);
        assert_eq!(calls[201..], [200, 50]);
        assert_eq!(results[7], Err("locked".to_string()));
        assert_eq!(results.iter().filter(|r| **r == Ok(true)).count(), 449);
        assert!(sidecar(7).exists());
        assert!(!sidecar(8).exists());
    }

    #[test]
    fn prune_empty_dirs_leaves_non_empty_folder_intact() {
        let dir = tempfile::tempdir().unwrap();
        let album = dir.path().join("Album");
        let empty_sub = album.join("empty");
        std::fs::create_dir_all(&empty_sub).unwrap();
        let note = album.join("notes.txt");
        std::fs::write(&note, b"keep me").unwrap();

        prune_empty_dirs(&[empty_sub.clone(), album.clone()]);
        assert!(!empty_sub.exists());
        assert!(album.exists());
        assert!(note.exists());
    }

    #[test]
    fn trash_exact_paths_never_strips_or_appends_part_or_touches_sidecars() {
        let dir = tempfile::tempdir().unwrap();
        let release = dir.path().join("Release");
        let release_part = dir.path().join("Release.part");
        let release_part_chunks = dir.path().join(format!("Release.part{CHUNK_META_SUFFIX}"));
        let pack = dir.path().join("Pack");
        let pack_part = dir.path().join("Pack.part");
        let pack_resume = dir.path().join(format!("Pack{RESUME_META_SUFFIX}"));
        std::fs::create_dir(&release).unwrap();
        std::fs::write(release.join("keep.txt"), b"user").unwrap();
        std::fs::create_dir(&release_part).unwrap();
        std::fs::write(release_part.join("a.bin"), b"torrent").unwrap();
        std::fs::write(&release_part_chunks, b"keep sidecar").unwrap();
        std::fs::create_dir(&pack).unwrap();
        std::fs::write(&pack_part, b"unrelated").unwrap();
        std::fs::write(&pack_resume, b"keep sidecar").unwrap();

        let rp = release_part.to_string_lossy().into_owned();
        let pk = pack.to_string_lossy().into_owned();
        let results = trash_exact_paths(
            &[rp.as_str(), pk.as_str(), "   "],
            |p| p == pack,
            |paths| {
                for path in paths {
                    if path.is_dir() {
                        std::fs::remove_dir_all(path).unwrap();
                    } else {
                        std::fs::remove_file(path).unwrap();
                    }
                }
                Ok(())
            },
        );

        assert_eq!(results, vec![Ok(true), Ok(false), Ok(false)]);
        assert!(!release_part.exists());
        assert!(release.exists());
        assert!(release.join("keep.txt").exists());
        assert!(release_part_chunks.exists());
        assert!(pack.exists());
        assert!(pack_part.exists());
        assert!(pack_resume.exists());
    }

    #[test]
    fn trash_torrent_sidecars_removes_only_exact_torrent_files() {
        let dir = tempfile::tempdir().unwrap();
        let torrent = dir.path().join("abc.torrent");
        let torrent_part = dir.path().join("abc.torrent.part");
        let torrent_chunks = dir.path().join(format!("abc.torrent{CHUNK_META_SUFFIX}"));
        std::fs::write(&torrent, b"meta").unwrap();
        std::fs::write(&torrent_part, b"keep").unwrap();
        std::fs::write(&torrent_chunks, b"keep").unwrap();

        trash_torrent_sidecars(std::slice::from_ref(&torrent), |paths| {
            for path in paths {
                std::fs::remove_file(path).unwrap();
            }
            Ok(())
        });

        assert!(!torrent.exists());
        assert!(torrent_part.exists());
        assert!(torrent_chunks.exists());
    }
}
