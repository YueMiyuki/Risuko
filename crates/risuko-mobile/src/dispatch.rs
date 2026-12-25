use std::path::PathBuf;
use std::sync::Arc;

use risuko_core::cookie_ops::RetryWithCookiesPayload;
use risuko_core::engine::usenet::{UsenetCredentials, UsenetProviderProfile};
use risuko_core::health::HealthPlatformContext;
use risuko_core::i18n::{is_rtl, AVAILABLE_LOCALES};
use risuko_core::parsers::batch_links::split_task_links_with_renames;
use risuko_core::parsers::curl::parse_curl_command;
use risuko_core::parsers::rename_pattern::build_outs;
use risuko_core::preferences::TRACKER_SOURCE_OPTIONS;
use risuko_core::share_service::{generate_qr_matrix, parse_share_input, ResolvedShareSession};
use risuko_core::stats_timeline::StatsPreset;
use risuko_core::{RisukoCore, TaskSortBy, TaskViewFilter};
use serde_json::{json, Map, Value};

fn req_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, String> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing string param: {key}"))
}

fn opt_str<'a>(params: &'a Value, key: &str) -> &'a str {
    params.get(key).and_then(Value::as_str).unwrap_or("")
}

fn opt_bool(params: &Value, key: &str, default: bool) -> bool {
    params.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn opt_u64(params: &Value, key: &str, default: u64) -> u64 {
    params.get(key).and_then(Value::as_u64).unwrap_or(default)
}

fn opt_string_vec(params: &Value, key: &str) -> Vec<String> {
    params
        .get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn to_val<T: serde::Serialize>(v: T) -> Result<Value, String> {
    serde_json::to_value(v).map_err(|e| e.to_string())
}

// Android reads only the first file of a listed task, and task_detail has the rest
fn trim_list_task(task: &mut Value) {
    let Some(task) = task.as_object_mut() else {
        return;
    };
    task.remove("chunkProgress");
    task.remove("mirrors");
    if let Some(bt) = task.get_mut("bittorrent").and_then(Value::as_object_mut) {
        bt.remove("announceList");
    }
    if let Some(files) = task.get_mut("files").and_then(Value::as_array_mut) {
        files.truncate(1);
        let uris = files.first_mut().and_then(|file| file.get_mut("uris"));
        if let Some(uris) = uris.and_then(Value::as_array_mut) {
            uris.truncate(1);
        }
    }
}

pub async fn dispatch_call(
    core: &Arc<RisukoCore>,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    match method {
        "get_config" => core.get_config(),
        "save_preference" => {
            let patch = params.get("patch").cloned().unwrap_or(params.clone());
            let skip_sync = opt_bool(&params, "skipSync", false);
            let changed = core.save_preference(patch, skip_sync).await?;
            Ok(json!({ "changed": changed }))
        }
        "get_i18n_bundle" => {
            let sys_loc = opt_str(&params, "systemLocale");
            if !sys_loc.trim().is_empty() {
                risuko_core::i18n::set_system_locale_hint(sys_loc);
                core.refresh_i18n();
            }
            let i18n = core.i18n();
            let locales: Vec<Value> = AVAILABLE_LOCALES
                .iter()
                .map(|l| json!({ "tag": l.tag, "label": l.native_label, "rtl": is_rtl(l.tag) }))
                .collect();
            Ok(json!({
                "locale": i18n.locale(),
                "rtl": i18n.is_rtl(),
                "strings": i18n.export_bundle(),
                "locales": locales,
            }))
        }
        "list_tasks" => {
            let view = match opt_str(&params, "view") {
                "active" => TaskViewFilter::Active,
                "waiting" => TaskViewFilter::Waiting,
                "scheduled" => TaskViewFilter::Scheduled,
                "completed" => TaskViewFilter::Completed,
                "stopped" => TaskViewFilter::Stopped,
                _ => TaskViewFilter::All,
            };
            let sort_by = match opt_str(&params, "sortBy") {
                "name" => TaskSortBy::Name,
                "size" => TaskSortBy::Size,
                "time" => TaskSortBy::Time,
                _ => TaskSortBy::Default,
            };
            let filter_text = opt_str(&params, "filterText");
            let filter_tag = opt_str(&params, "filterTag");
            let sort_desc = opt_bool(&params, "sortDesc", true);
            let mut snapshot = core
                .list_tasks(view, filter_text, filter_tag, sort_by, sort_desc)
                .await?;
            snapshot.tasks.iter_mut().for_each(trim_list_task);
            let mut list = to_val(snapshot)?;
            list["counts"]["retrying"] = core.policies.pending_retries().into();
            Ok(list)
        }
        "task_detail" => {
            let gid = req_str(&params, "gid")?;
            to_val(core.task_detail(gid).await?)
        }
        "add_uri" => {
            let uris = opt_string_vec(&params, "uris");
            let outs = params.get("outs").and_then(Value::as_array).map(|a| {
                a.iter()
                    .map(|v| v.as_str().unwrap_or("").to_string())
                    .collect::<Vec<_>>()
            });
            let options = params.get("options").cloned();
            let mirror_mode = opt_bool(&params, "mirrorMode", false);
            if mirror_mode {
                let out = outs
                    .and_then(|mut v| v.pop())
                    .filter(|s| !s.trim().is_empty());
                let gid = core.add_mirror_uri(uris, out, options).await?;
                to_val(vec![gid])
            } else {
                to_val(core.add_uri(uris, outs, options).await?)
            }
        }
        "parse_links" => {
            let raw = opt_str(&params, "raw");
            to_val(split_task_links_with_renames(raw))
        }
        "parse_curl" => {
            let raw = opt_str(&params, "raw");
            to_val(parse_curl_command(raw))
        }
        "build_rename_outs" => {
            let count = opt_u64(&params, "count", 0) as usize;
            let pattern = opt_str(&params, "pattern");
            to_val(build_outs(count, pattern))
        }
        "add_torrent_files" => {
            let paths = opt_string_vec(&params, "paths");
            let options = params.get("options").cloned();
            to_val(core.add_torrent_files(paths, options).await?)
        }
        "add_nzb_files" => {
            let paths = opt_string_vec(&params, "paths");
            let options = params.get("options").cloned();
            to_val(core.add_nzb_files(paths, options).await?)
        }
        "add_metalink_files" => {
            let paths = opt_string_vec(&params, "paths");
            let options = params.get("options").cloned();
            to_val(core.add_metalink_files(paths, options).await?)
        }
        "resolve_magnet" => {
            let uri = req_str(&params, "uri")?;
            let options = params.get("options").cloned();
            core.resolve_magnet(uri, options).await
        }
        "pause_task" => Ok(json!({ "gid": core.pause_task(req_str(&params, "gid")?).await? })),
        "stop_seeding" => Ok(json!({ "gid": core.stop_seeding(req_str(&params, "gid")?).await? })),
        "unpause_task" => Ok(json!({ "gid": core.unpause_task(req_str(&params, "gid")?).await? })),
        "restart_task" => Ok(json!({ "gid": core.restart_task(req_str(&params, "gid")?).await? })),
        "check_task_files" => {
            core.check_task_files(req_str(&params, "gid")?).await?;
            Ok(json!({ "ok": true }))
        }
        "batch_pause" => {
            let gids = opt_string_vec(&params, "gids");
            core.batch_pause(&gids).await?;
            Ok(json!({ "ok": true }))
        }
        "batch_resume" => {
            let gids = opt_string_vec(&params, "gids");
            core.batch_resume(&gids).await?;
            Ok(json!({ "ok": true }))
        }
        "batch_remove" => {
            let gids = opt_string_vec(&params, "gids");
            let delete_files = opt_bool(&params, "deleteFiles", false);
            core.batch_remove(&gids, delete_files).await?;
            Ok(json!({ "ok": true }))
        }
        "pause_all" => {
            core.pause_all().await?;
            Ok(json!({ "ok": true }))
        }
        "unpause_all" => {
            core.unpause_all().await?;
            Ok(json!({ "ok": true }))
        }
        "set_task_schedule" => {
            let gid = req_str(&params, "gid")?;
            let start_at = opt_u64(&params, "startAt", 0);
            core.set_task_schedule(gid, start_at).await?;
            Ok(json!({ "ok": true }))
        }
        "start_task_now" => {
            core.start_task_now(req_str(&params, "gid")?).await?;
            Ok(json!({ "ok": true }))
        }
        "get_missed_schedules" => to_val(core.get_missed_schedules().await?),
        "get_scheduled_starts" => to_val(core.scheduled_starts().await?),
        "update_task" => {
            let gid = req_str(&params, "gid")?;
            let patch = params.get("patch").cloned().unwrap_or_else(|| json!({}));
            core.update_task(gid, patch).await
        }
        "change_task_option" => {
            let gid = req_str(&params, "gid")?;
            let opts = params
                .get("options")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_else(Map::new);
            core.change_task_option(gid, opts).await?;
            Ok(json!({ "ok": true }))
        }
        "toggle_engine_mode" => to_val(core.toggle_engine_mode().await?),
        "sync_trackers" => {
            let mut urls = opt_string_vec(&params, "urls");
            if urls.is_empty() {
                urls = TRACKER_SOURCE_OPTIONS
                    .iter()
                    .take(2)
                    .map(|o| o.url.to_string())
                    .collect();
            }
            let merged = core.sync_trackers(urls).await?;
            Ok(json!({ "trackers": merged }))
        }
        "search_preferences" => {
            let query = opt_str(&params, "query");
            to_val(core.search_preferences(query, false))
        }
        "get_stats_timeline" => {
            let preset = StatsPreset::from_tag(opt_str(&params, "preset"));
            to_val(core.get_stats_timeline(preset).await?)
        }
        "run_health_checks" => {
            let slow = opt_bool(&params, "slowProbes", false);
            let categories = params
                .get("categories")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect::<Vec<_>>()
                });
            let platform = HealthPlatformContext {
                autostart_enabled: None,
                sleep_inhibit_active: opt_bool(&params, "sleepInhibitActive", false),
                vault_enabled: false,
            };
            to_val(
                core.run_health_checks(categories.as_deref(), slow, platform)
                    .await?,
            )
        }
        "list_log_files" => to_val(core.list_log_files()?),
        "read_log_file" => {
            let name = req_str(&params, "name")?;
            let levels = params.get("levels").and_then(Value::as_array).map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            });
            let search = params.get("search").and_then(Value::as_str);
            let mut log = to_val(core.read_log_file(name, levels.as_deref(), search)?)?;
            if let Some(entries) = log.get_mut("entries").and_then(Value::as_array_mut) {
                for entry in entries.iter_mut().filter_map(Value::as_object_mut) {
                    entry.remove("raw");
                }
            }
            Ok(log)
        }
        "auth_snapshot" => to_val(core.auth_snapshot()),
        "request_otp" => {
            let sent = core.request_otp(req_str(&params, "email")?).await?;
            Ok(json!({ "sent": sent }))
        }
        "verify_otp" => to_val(
            core.verify_otp(req_str(&params, "email")?, req_str(&params, "code")?)
                .await?,
        ),
        "github_oauth_url" => Ok(json!({ "url": core.github_oauth_url() })),
        "complete_github_login" => {
            to_val(core.complete_github_login(req_str(&params, "code")?).await)
        }
        "logout" => {
            core.logout().await?;
            Ok(json!({ "ok": true }))
        }
        "sync_now" => {
            let force = opt_bool(&params, "forceRestore", false);
            to_val(core.sync_now(force).await?)
        }
        "share_list" => to_val(core.share_list()),
        "share_start_send" => {
            let paths: Vec<PathBuf> = opt_string_vec(&params, "paths")
                .into_iter()
                .map(PathBuf::from)
                .collect();
            to_val(core.share_start_send(paths).await?)
        }
        "share_lookup_code" => {
            let input = parse_share_input(req_str(&params, "input")?);
            to_val(core.share_lookup_code(&input).await?)
        }
        "share_resolve_id" => {
            let share_id = req_str(&params, "shareId")?;
            to_val(core.share_resolve_id(share_id).await?)
        }
        "share_start_receive" => {
            let session: ResolvedShareSession = serde_json::from_value(
                params
                    .get("session")
                    .cloned()
                    .ok_or_else(|| "missing session".to_string())?,
            )
            .map_err(|e| e.to_string())?;
            let dest = PathBuf::from(req_str(&params, "destDir")?);
            to_val(core.share_start_receive(session, dest).await?)
        }
        "share_cancel" => {
            core.share_cancel(req_str(&params, "id")?).await?;
            Ok(json!({ "ok": true }))
        }
        "share_remove" => {
            core.share_remove(req_str(&params, "id")?);
            Ok(json!({ "ok": true }))
        }
        "generate_qr" => to_val(generate_qr_matrix(req_str(&params, "content")?)?),
        "usenet_test_profile" => {
            let profile: UsenetProviderProfile = serde_json::from_value(
                params
                    .get("profile")
                    .cloned()
                    .ok_or_else(|| "missing profile".to_string())?,
            )
            .map_err(|e| e.to_string())?;
            let username = params
                .get("username")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let password = params
                .get("password")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let inline = (username.is_some() || password.is_some())
                .then_some(UsenetCredentials { username, password });
            let res = core.usenet_test_profile(profile, inline).await;
            Ok(json!({ "message": res? }))
        }
        "retry_with_cookies" => {
            let gid = req_str(&params, "gid")?;
            let payload: RetryWithCookiesPayload =
                serde_json::from_value(params.get("payload").cloned().unwrap_or_else(|| json!({})))
                    .map_err(|e| e.to_string())?;
            core.retry_with_cookies(gid, payload).await?;
            Ok(json!({ "ok": true }))
        }
        "skip_cloudflare_host" => {
            core.skip_cloudflare_host(req_str(&params, "host")?);
            Ok(json!({ "ok": true }))
        }
        "reset_session" => {
            core.reset_session().await?;
            Ok(json!({ "ok": true }))
        }
        "restart_engine" => {
            core.restart_engine().await?;
            Ok(json!({ "ok": true }))
        }
        "stop_engine" => {
            core.stop_engine().await?;
            Ok(json!({ "ok": true }))
        }
        other => Err(format!("unknown method: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use risuko_core::paths::AppPaths;

    #[test]
    fn list_tasks_entry_keeps_only_what_the_list_reads() {
        let mut task = json!({
            "gid": "a",
            "chunkProgress": [1, 2],
            "mirrors": [{ "uri": "https://a.example/f" }],
            "bittorrent": { "info": { "name": "pack" }, "announceList": [["udp://t"]] },
            "files": [
                { "path": "/d/one", "uris": [{ "uri": "u1" }, { "uri": "u2" }] },
                { "path": "/d/two", "uris": [] },
            ],
        });
        trim_list_task(&mut task);
        assert_eq!(
            task,
            json!({
                "gid": "a",
                "bittorrent": { "info": { "name": "pack" } },
                "files": [{ "path": "/d/one", "uris": [{ "uri": "u1" }] }],
            })
        );
    }

    #[test]
    fn read_log_file_sends_each_line_once() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false)
                .expect("boot core");
        let logs = tmp.path().join("logs");
        std::fs::create_dir_all(&logs).expect("log dir");
        std::fs::write(logs.join("risuko.log"), "a plain line\n").expect("write log");
        core.runtime_handle().block_on(async {
            let log = dispatch_call(&core, "read_log_file", json!({ "name": "risuko.log" }))
                .await
                .expect("read");
            let entry = &log["entries"][0];
            assert_eq!(entry["message"], "a plain line");
            assert!(entry.get("raw").is_none());
        });
    }

    #[test]
    fn a_check_of_the_files_reaches_the_engine() {
        let _guard = crate::ENGINE_TESTS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().expect("tempdir");
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false)
                .expect("boot core");
        let free = std::net::TcpListener::bind("127.0.0.1:0").expect("free port");
        let port = free.local_addr().expect("address").port();
        drop(free);
        core.runtime_handle().block_on(async {
            core.save_preference(json!({ "rpc-listen-port": port }), true)
                .await
                .expect("save the port");
            core.start_engine().await.expect("start");
            let refused = dispatch_call(&core, "check_task_files", json!({ "gid": "none" })).await;
            assert_eq!(refused, Err("Torrent task none not found".to_string()));
            core.stop_engine().await.expect("stop");
        });
    }

    #[test]
    fn dispatches_config_i18n_search_and_qr() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false)
                .expect("boot core");
        core.runtime_handle().block_on(async {
            let cfg = dispatch_call(&core, "get_config", json!({}))
                .await
                .expect("cfg");
            assert!(cfg.is_object());

            let bundle = dispatch_call(&core, "get_i18n_bundle", json!({}))
                .await
                .expect("i18n");
            assert!(bundle.get("strings").and_then(Value::as_object).is_some());

            let hits = dispatch_call(&core, "search_preferences", json!({ "query": "proxy" }))
                .await
                .expect("search");
            assert!(hits.as_array().is_some_and(|a| !a.is_empty()));

            let qr = dispatch_call(
                &core,
                "generate_qr",
                json!({ "content": "https://risuko.app/s/ABC123" }),
            )
            .await
            .expect("qr");
            assert!(qr.get("width").and_then(Value::as_u64).unwrap_or(0) > 10);

            let health = dispatch_call(
                &core,
                "run_health_checks",
                json!({ "slowProbes": false, "categories": ["general"] }),
            )
            .await
            .expect("health");
            assert_eq!(
                health
                    .get("categories")
                    .and_then(Value::as_array)
                    .map(Vec::len),
                Some(1)
            );
        });
    }
}
