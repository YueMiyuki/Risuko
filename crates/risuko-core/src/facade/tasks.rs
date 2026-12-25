use std::collections::{BTreeSet, HashSet};
use std::future::Future;
use std::path::Path;
use std::time::Duration;

use risuko_engine::engine;
use risuko_engine::engine::manager::{media_downloads_supported, uri_kind, UriKind};
use risuko_engine::engine::options::{json_bool, EngineOptions};
use risuko_engine::engine::task::TaskPatch;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::cleanup::{
    delete_task_files, merge_stopped_task_detail, plan_file_cleanup, FileCleanup,
};
use super::{
    into_array, BatchAddResult, RemoveTaskOutcome, RisukoCore, TaskCounts, TaskListSnapshot,
    TaskSortBy, TaskViewFilter, MAX_METALINK_FILE_BYTES, MAX_NZB_FILE_BYTES, MAX_TASK_SCAN,
    MEDIA_INFO_TIMEOUT_SECS, TASK_PAGE_SIZE,
};
use crate::runtime_policies::{is_checking_files, parse_u64, task_display_name, CoreEvent};
use crate::search_index::normalize_search_text;
use crate::torrent_ops::{
    self, CreateTorrentProgress, CreateTorrentRequest, CreateTorrentResult, TorrentSourceInfo,
    MAX_TORRENT_FILE_BYTES, TEMP_DOWNLOAD_SUFFIX,
};
use crate::utils::saved_login::saved_login_fits;

impl RisukoCore {
    pub async fn list_tasks(
        &self,
        view: TaskViewFilter,
        filter_text: &str,
        filter_tag: &str,
        sort_by: TaskSortBy,
        sort_desc: bool,
    ) -> Result<TaskListSnapshot, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let summary_keys: Vec<String> = [
            "gid",
            "status",
            "kind",
            "totalLength",
            "completedLength",
            "downloadSpeed",
            "uploadSpeed",
            "uploadLength",
            "connections",
            "dir",
            "tag",
            "routingLabel",
            "files",
            "mirrors",
            "errorCode",
            "errorMessage",
            "missingParts",
            "createdAt",
            "completedAt",
            "startAt",
            "scheduleMissed",
            "seeder",
            "seedingTime",
            "infoHash",
            "infoHashV2",
            "metaVersion",
            "pieceLength",
            "numPieces",
            "bittorrent",
            "numSeeders",
            "numPeers",
            "ed2kLink",
            "ed2kKad",
            "m3u8Link",
            "chunkProgress",
            "usenetStage",
            "usenetWarning",
            "usenetRepairFailure",
            "verifiedLength",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let active = into_array(mgr.tell_active(&summary_keys).await);
        let waiting = collect_paginated_tasks(|offset, num| {
            let mgr = &mgr;
            let keys = &summary_keys;
            async move { mgr.tell_waiting(offset as i64, num, keys).await }
        })
        .await;
        let stopped = collect_paginated_tasks(|offset, num| {
            let mgr = &mgr;
            let keys = &summary_keys;
            async move { mgr.tell_stopped(offset as i64, num, keys).await }
        })
        .await;
        let scheduled = collect_paginated_tasks(|offset, num| {
            let mgr = &mgr;
            let keys = &summary_keys;
            async move { mgr.tell_scheduled(offset as i64, num, keys).await }
        })
        .await;
        let stat = mgr.get_global_stat().await;

        let mut total_bytes = 0u64;
        let mut completed_bytes = 0u64;
        for t in &active {
            total_bytes = total_bytes.saturating_add(parse_u64(t.get("totalLength")));
            completed_bytes = completed_bytes.saturating_add(parse_u64(t.get("completedLength")));
        }
        let overall_progress = if active.is_empty() || total_bytes == 0 {
            -1.0
        } else {
            (completed_bytes as f64 / total_bytes as f64).clamp(0.0, 1.0)
        };

        let (counts, mut tasks) = arrange_task_view(view, active, waiting, scheduled, stopped);

        let mut tags = BTreeSet::new();
        let mut tab_total_bytes = 0u64;
        let mut tab_completed_bytes = 0u64;
        for t in &tasks {
            if let Some(tag) = t
                .get("tag")
                .or_else(|| t.get("routingLabel"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                tags.insert(tag.to_lowercase());
            }
            if t.get("status").and_then(Value::as_str) != Some("scheduled") {
                tab_total_bytes = tab_total_bytes.saturating_add(parse_u64(t.get("totalLength")));
                tab_completed_bytes =
                    tab_completed_bytes.saturating_add(parse_u64(t.get("completedLength")));
            }
        }

        let q = filter_text.trim().to_lowercase();
        let tag_q = filter_tag.trim().to_lowercase();
        if !q.is_empty() || !tag_q.is_empty() {
            tasks.retain(|t| {
                if !tag_q.is_empty() {
                    let task_tag = t
                        .get("tag")
                        .or_else(|| t.get("routingLabel"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("")
                        .to_lowercase();
                    if task_tag != tag_q {
                        return false;
                    }
                }
                if !q.is_empty() {
                    let gid = t.get("gid").and_then(Value::as_str).unwrap_or("");
                    let name = task_display_name(t, gid).to_lowercase();
                    return name.contains(&q) || gid.to_lowercase().contains(&q);
                }
                true
            });
        }

        match sort_by {
            TaskSortBy::Default => {}
            TaskSortBy::Name => {
                tasks.sort_by_cached_key(|t| {
                    let name = task_display_name(t, "");
                    (normalize_search_text(&name), name.to_lowercase())
                });
            }
            TaskSortBy::Size => {
                tasks.sort_by_key(|t| parse_u64(t.get("totalLength")));
            }
            TaskSortBy::Time => {
                tasks.sort_by_key(|t| {
                    parse_u64(t.get("completedAt").or_else(|| t.get("createdAt")))
                });
            }
        }
        if sort_desc && sort_by != TaskSortBy::Default {
            tasks.reverse();
        }

        Ok(TaskListSnapshot {
            tasks,
            counts,
            tags: tags.into_iter().collect(),
            download_speed: parse_u64(stat.get("downloadSpeed")),
            upload_speed: parse_u64(stat.get("uploadSpeed")),
            overall_progress,
            tab_total_bytes,
            tab_completed_bytes,
        })
    }

    pub async fn add_batch<T>(&self, adds: impl Future<Output = T>) -> T {
        let out = ADD_BATCH.scope((), adds).await;
        if let Some(mgr) = engine::get_manager().await {
            let _ = mgr.save_session().await;
        }
        out
    }

    pub async fn add_uri(
        &self,
        uris: Vec<String>,
        outs: Option<Vec<String>>,
        options: Option<Value>,
    ) -> Result<Vec<String>, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let base_opts = match options.unwrap_or(Value::Object(Map::new())) {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let cleaned_uris: Vec<String> = uris
            .into_iter()
            .map(|u| {
                let t = u.trim();
                engine::torrent::decode_thunder_uri(t).unwrap_or_else(|| t.to_string())
            })
            .filter(|u| !u.is_empty())
            .collect();
        if cleaned_uris.is_empty() {
            return Err("No valid URIs provided".to_string());
        }

        let saved_login_sink = if let Some(login_id) = base_opts
            .get("saved-login")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.upload_sinks
                .list_sinks()
                .await
                .into_iter()
                .find(|s| s.id == login_id)
        } else {
            None
        };

        let mut gids = Vec::with_capacity(cleaned_uris.len());
        let mut first_err: Option<String> = None;
        for (idx, uri) in cleaned_uris.into_iter().enumerate() {
            let mut opts = base_opts.clone();
            if opts.contains_key("saved-login") {
                let fits = saved_login_sink
                    .as_ref()
                    .is_some_and(|sink| saved_login_fits(&sink.config, &uri));
                if !fits {
                    opts.remove("saved-login");
                }
            }
            let lower = uri.to_ascii_lowercase();
            let path_part = lower.split(['?', '#']).next().unwrap_or(&lower);
            let is_nzb = (lower.starts_with("http://") || lower.starts_with("https://"))
                && path_part.ends_with(".nzb");
            let kind = uri_kind(&uri, &opts);
            let should_append_part =
                is_nzb || !matches!(kind, UriKind::M3u8 | UriKind::Media | UriKind::LegacyP2p(_));

            if let Some(custom_out) = outs
                .as_ref()
                .and_then(|o| o.get(idx))
                .filter(|s| !s.trim().is_empty())
            {
                let out_name = if should_append_part {
                    append_part_suffix(custom_out)
                } else {
                    custom_out.trim().to_string()
                };
                opts.insert("out".into(), Value::String(out_name));
            } else if let Some(existing_out) = opts
                .get("out")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
            {
                let out_name = if should_append_part {
                    append_part_suffix(&existing_out)
                } else {
                    existing_out.trim().to_string()
                };
                opts.insert("out".into(), Value::String(out_name));
            } else if !is_nzb && matches!(kind, UriKind::Http | UriKind::Ftp) {
                let inferred = infer_out_from_uri(&uri);
                if !inferred.is_empty() {
                    opts.insert("out".into(), Value::String(append_part_suffix(&inferred)));
                }
            }

            let add_res = if is_nzb {
                if !opts.contains_key("usenet-source-name") {
                    if let Some(src_name) = nzb_source_name_from_url(&uri) {
                        opts.insert("usenet-source-name".into(), Value::String(src_name));
                    }
                }
                let fetch_opts = merge_global_and_task_opts(&mgr, &opts).await;
                match engine::http::fetch_for_nzb(&uri, &fetch_opts).await {
                    Ok(bytes) => mgr.add_nzb_task(bytes, opts).await,
                    Err(e) => Err(e),
                }
            } else {
                match kind {
                    UriKind::Magnet => mgr.add_magnet_task(&uri, opts).await,
                    UriKind::M3u8 => mgr.add_m3u8_task(&uri, opts).await,
                    UriKind::Ed2k => mgr.add_ed2k_task(&uri, opts).await,
                    UriKind::Ftp => mgr.add_ftp_task(&uri, opts).await,
                    UriKind::Media => mgr.add_media_task(&uri, opts).await,
                    UriKind::LegacyP2p(kind) => mgr.add_legacy_p2p_task(kind, &uri, opts).await,
                    UriKind::Http => mgr.add_http_task(vec![uri], opts).await,
                }
            };
            match add_res {
                Ok(gid) => gids.push(gid),
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
        if gids.is_empty() {
            return Err(first_err.unwrap_or_else(|| "Failed to add URI".to_string()));
        }
        save_after_add(&mgr).await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        Ok(gids)
    }

    pub async fn add_mirror_uri(
        &self,
        uris: Vec<String>,
        out: Option<String>,
        options: Option<Value>,
    ) -> Result<String, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let mut opts = match options.unwrap_or(Value::Object(Map::new())) {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let cleaned_uris: Vec<String> = uris
            .into_iter()
            .map(|u| {
                let t = u.trim();
                engine::torrent::decode_thunder_uri(t).unwrap_or_else(|| t.to_string())
            })
            .filter(|u| !u.is_empty())
            .collect();
        if cleaned_uris.is_empty() {
            return Err("No valid URIs provided".to_string());
        }
        for uri in &cleaned_uris {
            let lower = uri.to_ascii_lowercase();
            let path_part = lower.split(['?', '#']).next().unwrap_or(&lower);
            if !matches!(uri_kind(uri, &opts), UriKind::Http) || path_part.ends_with(".nzb") {
                return Err(format!(
                    "Mirror URI must be a plain HTTP/HTTPS file URL: {uri}"
                ));
            }
        }
        if let Some(custom_out) = out.as_deref().filter(|s| !s.trim().is_empty()) {
            opts.insert("out".into(), Value::String(append_part_suffix(custom_out)));
        } else if let Some(existing_out) = opts
            .get("out")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
        {
            opts.insert(
                "out".into(),
                Value::String(append_part_suffix(&existing_out)),
            );
        } else if let Some(first_uri) = cleaned_uris.first() {
            let inferred = infer_out_from_uri(first_uri);
            if !inferred.is_empty() {
                opts.insert("out".into(), Value::String(append_part_suffix(&inferred)));
            }
        }
        let gid = mgr.add_http_task(cleaned_uris, opts).await?;
        save_after_add(&mgr).await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        Ok(gid)
    }

    pub async fn add_torrent_files(
        &self,
        paths: Vec<String>,
        options: Option<Value>,
    ) -> Result<Vec<BatchAddResult>, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let base_opts = match options.unwrap_or(Value::Object(Map::new())) {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let multi = paths.len() > 1;
        let mut results = Vec::with_capacity(paths.len());
        let mut added_any = false;
        for path in paths {
            let mut opts = base_opts.clone();
            if multi {
                opts.remove("out");
            }
            let res = async {
                let bytes = read_validated_task_file(
                    &path,
                    &["torrent"],
                    MAX_TORRENT_FILE_BYTES,
                    "torrent",
                )
                .await?;
                let fallback = Path::new(&path)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("download");
                let (is_multi, root_name) = torrent_ops::inspect_torrent_metadata(&bytes, fallback)
                    .unwrap_or_else(|_| (false, fallback.to_string()));
                if is_multi {
                    opts.remove("out");
                } else {
                    let current = opts
                        .get("out")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(&root_name)
                        .to_string();
                    opts.insert("out".into(), Value::String(append_part_suffix(&current)));
                }
                mgr.add_torrent_task(bytes, opts).await
            }
            .await;
            match res {
                Ok(gid) => {
                    added_any = true;
                    results.push(BatchAddResult {
                        path,
                        gid: Some(gid),
                        error: None,
                    });
                }
                Err(e) => results.push(BatchAddResult {
                    path,
                    gid: None,
                    error: Some(e),
                }),
            }
        }
        if added_any {
            save_after_add(&mgr).await;
            self.policies.ensure_active_sampler(&self.runtime_handle());
        }
        Ok(results)
    }

    pub async fn add_nzb_files(
        &self,
        paths: Vec<String>,
        options: Option<Value>,
    ) -> Result<Vec<BatchAddResult>, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let base_opts = match options.unwrap_or(Value::Object(Map::new())) {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let mut results = Vec::with_capacity(paths.len());
        let mut added_any = false;
        for path in paths {
            let mut opts = base_opts.clone();
            let name = Path::new(&path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("download.nzb")
                .to_string();
            opts.insert("usenet-source-name".into(), Value::String(name));
            let res = async {
                let bytes =
                    read_validated_task_file(&path, &["nzb"], MAX_NZB_FILE_BYTES, "NZB").await?;
                mgr.add_nzb_task(bytes, opts).await
            }
            .await;
            match res {
                Ok(gid) => {
                    added_any = true;
                    results.push(BatchAddResult {
                        path,
                        gid: Some(gid),
                        error: None,
                    });
                }
                Err(e) => results.push(BatchAddResult {
                    path,
                    gid: None,
                    error: Some(e),
                }),
            }
        }
        if added_any {
            save_after_add(&mgr).await;
            self.policies.ensure_active_sampler(&self.runtime_handle());
        }
        Ok(results)
    }

    pub async fn add_metalink_files(
        &self,
        paths: Vec<String>,
        options: Option<Value>,
    ) -> Result<Vec<BatchAddResult>, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let base_opts = match options.unwrap_or(Value::Object(Map::new())) {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let mut results = Vec::with_capacity(paths.len());
        let mut added_any = false;
        for path in paths {
            let mut opts = base_opts.clone();
            opts.remove("out");
            let res = async {
                let bytes = read_validated_task_file(
                    &path,
                    &["meta4", "metalink"],
                    MAX_METALINK_FILE_BYTES,
                    "metalink",
                )
                .await?;
                mgr.add_metalink_task(bytes, opts).await
            }
            .await;
            match res {
                Ok(gid) => {
                    added_any = true;
                    results.push(BatchAddResult {
                        path,
                        gid: Some(gid),
                        error: None,
                    });
                }
                Err(e) => results.push(BatchAddResult {
                    path,
                    gid: None,
                    error: Some(e),
                }),
            }
        }
        if added_any {
            save_after_add(&mgr).await;
            self.policies.ensure_active_sampler(&self.runtime_handle());
        }
        Ok(results)
    }

    pub async fn get_media_info(&self, url: &str, options: Option<Value>) -> Result<Value, String> {
        if !media_downloads_supported() {
            return Err("Media downloads are not supported on this platform".to_string());
        }
        let task_opts = match options.unwrap_or(Value::Object(Map::new())) {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let force_ytdlp = task_opts
            .get("force-ytdlp")
            .or_else(|| task_opts.get("forceYtdlp"))
            .and_then(json_bool)
            .unwrap_or(false);
        if !force_ytdlp && !engine::media::is_media_uri(url) {
            return Err("Not a supported media URL".to_string());
        }
        let opts = if let Some(mgr) = engine::get_manager().await {
            merge_global_and_task_opts(&mgr, &task_opts).await
        } else {
            let mut merged = {
                let cfg = self.config.lock().map_err(|e| e.to_string())?;
                EngineOptions::from_config(cfg.get_system_config(), cfg.get_user_config()).global
            };
            for (k, v) in task_opts {
                merged.insert(k, v);
            }
            merged
        };
        let info = tokio::time::timeout(
            Duration::from_secs(MEDIA_INFO_TIMEOUT_SECS),
            engine::media::get_media_info(url, &opts),
        )
        .await
        .map_err(|_| "Timed out fetching media info".to_string())??;
        serde_json::to_value(info).map_err(|e| e.to_string())
    }

    pub async fn resolve_magnet(&self, uri: &str, options: Option<Value>) -> Result<Value, String> {
        let magnet_uri = uri.trim();
        if !engine::torrent::is_magnet_uri(magnet_uri) {
            return Err("Not a valid magnet URI".to_string());
        }
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let opts = match options.unwrap_or(Value::Object(Map::new())) {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let files = tokio::time::timeout(
            Duration::from_secs(60),
            mgr.resolve_magnet_metadata(magnet_uri, opts, 60),
        )
        .await
        .map_err(|_| "Timed out resolving magnet metadata".to_string())??;
        let file_count = files.len();
        let result_files: Vec<Value> = files
            .iter()
            .map(|f| {
                let name = Path::new(&f.path)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| f.path.clone());
                json!({
                    "path": f.path,
                    "length": f.length,
                    "name": name,
                    "index": f.index + 1,
                })
            })
            .collect();
        let mut payload = Map::new();
        if let Some(name) = infer_magnet_name(magnet_uri, &files) {
            payload.insert("name".into(), Value::String(name));
        }
        payload.insert("files".into(), Value::Array(result_files));
        payload.insert("fileCount".into(), Value::from(file_count));
        Ok(Value::Object(payload))
    }

    pub async fn pause_task(&self, gid: &str) -> Result<String, String> {
        self.policies.mark_ui_pause(gid);
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.pause(gid).await?;
        let _ = mgr.save_session().await;
        Ok(gid.to_string())
    }

    pub async fn stop_seeding(&self, gid: &str) -> Result<String, String> {
        self.policies.mark_ui_pause(gid);
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.pause(gid).await?;
        let mut opts = Map::new();
        crate::utils::seeding_rule::SeedingRule::NoSeed.apply_to_options(&mut opts);
        mgr.change_option(gid, opts).await?;
        let _ = mgr.save_session().await;
        self.policies.clear_seeding_notified(gid);
        self.policies.emit(CoreEvent::TaskListChanged);
        Ok(gid.to_string())
    }

    pub async fn unpause_task(&self, gid: &str) -> Result<String, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.unpause(gid).await?;
        let _ = mgr.save_session().await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        Ok(gid.to_string())
    }

    pub async fn restart_task(&self, gid: &str) -> Result<String, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.restart_task(gid).await?;
        let _ = mgr.save_session().await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        Ok(gid.to_string())
    }

    pub async fn check_task_files(&self, gid: &str) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        self.policies
            .count_anew_after_check(vec![gid.to_string()])
            .await;
        if let Err(e) = mgr.check_files_again(gid).await {
            self.policies.cancel_count_anew(gid);
            return Err(e);
        }
        self.policies.cancel_shutdown_countdown();
        self.policies.clear_retry_state(gid);
        let _ = mgr.save_session().await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        self.policies.emit(CoreEvent::TaskListChanged);
        Ok(())
    }

    pub async fn remove_task(&self, gid: &str, delete_files: bool) -> Result<(), String> {
        let outcome = self.remove_task_detailed(gid, delete_files).await?;
        if let Some(err) = outcome.file_cleanup_error {
            return Err(err);
        }
        Ok(())
    }

    pub async fn remove_task_detailed(
        &self,
        gid: &str,
        delete_files: bool,
    ) -> Result<RemoveTaskOutcome, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let cleanup = self.remove_task_internal(gid, delete_files).await?;
        let _ = mgr.save_session().await;
        let file_cleanup_error =
            delete_task_files(mgr, &[gid.to_string()], cleanup.into_iter().collect()).await;
        self.policies.emit(CoreEvent::TaskListChanged);
        Ok(RemoveTaskOutcome { file_cleanup_error })
    }

    pub(super) async fn remove_task_internal(
        &self,
        gid: &str,
        delete_files: bool,
    ) -> Result<Option<FileCleanup>, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let mut task = mgr.tell_status_detail(gid).await.ok();
        let status = task
            .as_ref()
            .and_then(|t| t.get("status").and_then(Value::as_str))
            .unwrap_or("");
        if !matches!(status, "complete" | "error" | "removed") {
            let _ = mgr.remove(gid).await;
            // Until the download has stopped, its files can still get their final names
            let stopped = mgr.tell_status_detail(gid).await.ok();
            if let (Some(task), Some(stopped)) = (&mut task, stopped) {
                merge_stopped_task_detail(task, stopped);
            }
        }
        let _ = mgr.remove_download_result(gid).await;
        self.policies.evict_speed_history(gid);
        self.policies.clear_cloudflare_retried(gid);
        self.policies.clear_seeding_notified(gid);
        self.policies.clear_retry_state(gid);
        Ok(task.filter(|_| delete_files).map(plan_file_cleanup))
    }

    pub async fn batch_pause(&self, gids: &[String]) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let mut first_err: Option<String> = None;
        for gid in &running_last(gids, &mgr.tell_active(&["gid".into()]).await) {
            self.policies.mark_ui_pause(gid);
            if let Err(e) = mgr.pause(gid).await {
                first_err.get_or_insert(e);
            }
        }
        let _ = mgr.save_session().await;
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    pub async fn batch_resume(&self, gids: &[String]) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let mut first_err: Option<String> = None;
        for gid in gids {
            if let Err(e) = mgr.unpause(gid).await {
                first_err.get_or_insert(e);
            }
        }
        let _ = mgr.save_session().await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    pub async fn batch_remove(&self, gids: &[String], delete_files: bool) -> Result<(), String> {
        let outcome = self.batch_remove_detailed(gids, delete_files).await?;
        if let Some(err) = outcome.file_cleanup_error {
            return Err(err);
        }
        Ok(())
    }

    pub async fn batch_remove_detailed(
        &self,
        gids: &[String],
        delete_files: bool,
    ) -> Result<RemoveTaskOutcome, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let mut first_task_err: Option<String> = None;
        let mut cleanups = Vec::new();
        for gid in &running_last(gids, &mgr.tell_active(&["gid".into()]).await) {
            match self.remove_task_internal(gid, delete_files).await {
                Ok(cleanup) => cleanups.extend(cleanup),
                Err(e) => {
                    first_task_err.get_or_insert(e);
                }
            }
        }
        let _ = mgr.save_session().await;
        let file_cleanup_error = delete_task_files(mgr, gids, cleanups).await;
        self.policies.emit(CoreEvent::TaskListChanged);
        if let Some(e) = first_task_err {
            return Err(e);
        }
        Ok(RemoveTaskOutcome { file_cleanup_error })
    }

    pub async fn pause_all(&self) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        self.policies.mark_all_ui_pauses();
        let active = mgr.tell_active(&["gid".into()]).await;
        if let Some(arr) = active.as_array() {
            for t in arr {
                if let Some(gid) = t.get("gid").and_then(Value::as_str) {
                    self.policies.mark_ui_pause(gid);
                }
            }
        }
        mgr.pause_all().await;
        let _ = mgr.save_session().await;
        Ok(())
    }

    pub async fn unpause_all(&self) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.unpause_all().await;
        let _ = mgr.save_session().await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        Ok(())
    }

    pub async fn purge_download_result(&self) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        self.policies.clear_all_retries();
        mgr.purge_download_result().await;
        let _ = self.stats.clear().await;
        let _ = mgr.save_session().await;
        self.policies.emit(CoreEvent::TaskListChanged);
        Ok(())
    }

    pub async fn reorder_tasks(
        &self,
        gids: Vec<String>,
        target_gid: String,
        after: bool,
    ) -> Result<(), String> {
        if gids.is_empty() || target_gid.trim().is_empty() || gids.contains(&target_gid) {
            return Ok(());
        }
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.move_tasks(&gids, &target_gid, after).await?;
        let _ = mgr.save_session().await;
        self.policies.emit(CoreEvent::TaskListChanged);
        Ok(())
    }

    pub async fn set_task_schedule(&self, gid: &str, start_at: u64) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.set_task_schedule(gid, start_at).await?;
        let _ = mgr.save_session().await;
        self.policies.emit(CoreEvent::TaskListChanged);
        Ok(())
    }

    pub async fn start_task_now(&self, gid: &str) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.start_task_now(gid).await?;
        let _ = mgr.save_session().await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        self.policies.emit(CoreEvent::TaskListChanged);
        Ok(())
    }

    async fn scheduled_tasks(&self, keys: &[String]) -> Result<Vec<Value>, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        Ok(collect_paginated_tasks(|offset, num| {
            let mgr = &mgr;
            async move { mgr.tell_scheduled(offset as i64, num, keys).await }
        })
        .await)
    }

    pub async fn get_missed_schedules(&self) -> Result<Vec<Value>, String> {
        let now_secs = risuko_util::now_secs();
        let mut scheduled = self.scheduled_tasks(&[]).await?;
        scheduled.retain(|t| is_missed_schedule_task(t, now_secs));
        Ok(scheduled)
    }

    pub async fn scheduled_starts(&self) -> Result<Vec<u64>, String> {
        let keys = ["startAt", "scheduleMissed"].map(String::from);
        let scheduled = self.scheduled_tasks(&keys).await?;
        Ok(pending_starts(&scheduled, risuko_util::now_secs()))
    }

    pub async fn update_task(&self, gid: &str, patch: Value) -> Result<Value, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let parsed: TaskPatch = serde_json::from_value(patch).map_err(|e| e.to_string())?;
        let out = mgr.update_task(gid, parsed).await?;
        self.policies.emit(CoreEvent::TaskListChanged);
        serde_json::to_value(out).map_err(|e| e.to_string())
    }

    pub async fn get_task_option(&self, gid: &str) -> Result<Value, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.get_option(gid).await
    }

    pub async fn change_task_option(
        &self,
        gid: &str,
        options: Map<String, Value>,
    ) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.change_option(gid, options).await?;
        let _ = mgr.save_session().await;
        Ok(())
    }

    pub async fn inspect_torrent_source(&self, path: String) -> Result<TorrentSourceInfo, String> {
        torrent_ops::inspect_torrent_source(path).await
    }

    pub async fn create_torrent<F>(
        &self,
        id: String,
        req: CreateTorrentRequest,
        on_progress: F,
    ) -> Result<CreateTorrentResult, String>
    where
        F: Fn(CreateTorrentProgress) + Send + Sync + 'static,
    {
        self.torrent_create
            .create_torrent(id, req, on_progress)
            .await
    }

    pub fn cancel_create_torrent(&self, id: &str) {
        self.torrent_create.cancel(id);
    }
}

tokio::task_local! {
    static ADD_BATCH: ();
}

async fn save_after_add(mgr: &engine::manager::TaskManager) {
    if ADD_BATCH.try_with(|()| ()).is_err() {
        let _ = mgr.save_session().await;
    }
}

fn arrange_task_view(
    view: TaskViewFilter,
    active: Vec<Value>,
    waiting: Vec<Value>,
    scheduled: Vec<Value>,
    stopped: Vec<Value>,
) -> (TaskCounts, Vec<Value>) {
    let has_status =
        |task: &Value, status: &str| task.get("status").and_then(Value::as_str) == Some(status);
    let completed = stopped.iter().filter(|t| has_status(t, "complete")).count();
    let now_secs = risuko_util::now_secs();
    let counts = TaskCounts {
        all: active.len() + waiting.len() + scheduled.len() + stopped.len(),
        active: active.len(),
        waiting: waiting.len(),
        paused: waiting.iter().filter(|t| has_status(t, "paused")).count(),
        scheduled: scheduled.len(),
        missed: scheduled
            .iter()
            .filter(|t| is_missed_schedule_task(t, now_secs))
            .count(),
        completed,
        stopped: stopped.len() - completed,
        checking: active.iter().filter(|t| is_checking_files(t)).count(),
    };
    let tasks = match view {
        TaskViewFilter::All => {
            let mut all = active;
            all.reserve(counts.all - all.len());
            all.extend(waiting);
            all.extend(scheduled);
            all.extend(stopped);
            all
        }
        TaskViewFilter::Active => active,
        TaskViewFilter::Waiting => waiting,
        TaskViewFilter::Scheduled => scheduled,
        TaskViewFilter::Completed => stopped
            .into_iter()
            .filter(|t| has_status(t, "complete"))
            .collect(),
        TaskViewFilter::Stopped => stopped
            .into_iter()
            .filter(|t| !has_status(t, "complete"))
            .collect(),
    };
    (counts, tasks)
}

// A slot freed by a running task would start a queued one that is next in the same batch
fn running_last(gids: &[String], active: &Value) -> Vec<String> {
    let running: HashSet<&str> = active
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|task| task.get("gid").and_then(Value::as_str))
        .collect();
    let mut ordered = gids.to_vec();
    ordered.sort_by_key(|gid| running.contains(gid.as_str()));
    ordered
}

async fn collect_paginated_tasks<F, Fut>(mut fetch_page: F) -> Vec<Value>
where
    F: FnMut(usize, usize) -> Fut,
    Fut: std::future::Future<Output = Value>,
{
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset < MAX_TASK_SCAN {
        let limit = TASK_PAGE_SIZE.min(MAX_TASK_SCAN - offset);
        let page = into_array(fetch_page(offset, limit).await);
        let len = page.len();
        out.extend(page);
        if len < limit {
            break;
        }
        offset += len;
    }
    out
}

async fn read_validated_task_file(
    path: &str,
    allowed_exts: &[&str],
    max_bytes: u64,
    label: &str,
) -> Result<Vec<u8>, String> {
    let ext = Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !allowed_exts.iter().any(|e| *e == ext) {
        return Err(format!("Unsupported {label} file extension"));
    }
    let meta = tokio::fs::metadata(path)
        .await
        .map_err(|e| format!("Failed to inspect {label} file: {e}"))?;
    if !meta.is_file() {
        return Err(format!("Path is not a {label} file"));
    }
    if meta.len() == 0 {
        return Err(format!("{label} file is empty"));
    }
    if meta.len() > max_bytes {
        return Err(format!("{label} file exceeds size limit"));
    }
    tokio::fs::read(path)
        .await
        .map_err(|e| format!("Failed to read {label} file: {e}"))
}

fn nzb_source_name_from_url(uri: &str) -> Option<String> {
    let parsed = risuko_http::Url::parse(uri).ok()?;
    let seg = parsed.path_segments()?.rfind(|s| !s.is_empty())?;
    let decoded = percent_encoding::percent_decode_str(seg)
        .decode_utf8_lossy()
        .trim()
        .to_string();
    if decoded.is_empty() {
        None
    } else {
        Some(decoded)
    }
}

fn infer_out_from_uri(uri: &str) -> String {
    let raw = uri.trim();
    if raw.is_empty() {
        return String::new();
    }
    let without_hash = raw.split('#').next().unwrap_or(raw);
    let without_query = without_hash.split('?').next().unwrap_or(without_hash);
    let candidate = without_query.rsplit('/').next().unwrap_or("").trim();
    let decoded = percent_encoding::percent_decode_str(candidate)
        .decode_utf8_lossy()
        .trim()
        .to_string();
    if decoded.is_empty()
        || !decoded.contains('.')
        || decoded.contains('/')
        || decoded.contains('\\')
        || decoded.starts_with('.')
        || decoded.ends_with('.')
    {
        let mut hasher = Sha256::new();
        hasher.update(raw.as_bytes());
        let digest = hasher.finalize();
        let hex: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
        return format!("download-{hex}");
    }
    decoded
}

fn append_part_suffix(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.to_ascii_lowercase().ends_with(TEMP_DOWNLOAD_SUFFIX) {
        trimmed.to_string()
    } else {
        format!("{trimmed}{TEMP_DOWNLOAD_SUFFIX}")
    }
}

async fn merge_global_and_task_opts(
    mgr: &engine::manager::TaskManager,
    opts: &Map<String, Value>,
) -> Map<String, Value> {
    let mut merged = mgr
        .get_global_option()
        .await
        .as_object()
        .cloned()
        .unwrap_or_default();
    for (k, v) in opts {
        merged.insert(k.clone(), v.clone());
    }
    merged
}

fn is_missed_schedule_task(task: &Value, now_secs: u64) -> bool {
    if let Some(flag) = task.get("scheduleMissed").and_then(Value::as_bool) {
        return flag;
    }
    let start = parse_u64(task.get("scheduledAt").or_else(|| task.get("startAt")));
    start > 0 && now_secs.saturating_sub(start) > 300
}

fn pending_starts(tasks: &[Value], now_secs: u64) -> Vec<u64> {
    let mut starts: Vec<u64> = tasks
        .iter()
        .filter(|t| !is_missed_schedule_task(t, now_secs))
        .map(|t| parse_u64(t.get("startAt")))
        .filter(|&start| start > 0)
        .collect();
    starts.sort_unstable();
    starts
}

fn infer_magnet_name(
    magnet_uri: &str,
    files: &[engine::torrent::TorrentFileInfo],
) -> Option<String> {
    if files.len() == 1 {
        let p = files[0].path.trim();
        if !p.is_empty() && !p.contains(['/', '\\']) {
            return Some(p.to_string());
        }
    }
    if let Some(dn) = risuko_bt::Magnet::parse(magnet_uri)
        .ok()
        .and_then(|m| m.display_name)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Some(dn);
    }
    if !files.is_empty() {
        let first_root = files[0]
            .path
            .split(['/', '\\'])
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(root) = first_root {
            if files.len() == 1
                || files.iter().all(|f| {
                    f.path.contains(['/', '\\'])
                        && f.path.split(['/', '\\']).next().map(str::trim) == Some(root)
                })
            {
                return Some(root.to_string());
            }
        }
    }
    files
        .first()
        .and_then(|f| Path::new(&f.path).file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
}

#[cfg(test)]
mod tests;
