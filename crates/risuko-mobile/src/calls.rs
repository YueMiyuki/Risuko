use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use risuko_core::cookie_ops::RetryWithCookiesPayload;
use risuko_core::engine::task::TaskPatch;
use risuko_core::engine::usenet::{UsenetCredentials, UsenetProviderProfile};
use risuko_core::facade::TaskOptions;
use risuko_core::health::HealthPlatformContext;
use risuko_core::i18n::AVAILABLE_LOCALES;
use risuko_core::parsers::batch_links::split_task_links_with_renames;
use risuko_core::parsers::curl::parse_curl_command;
use risuko_core::parsers::rename_pattern::build_outs;
use risuko_core::preferences::TRACKER_SOURCE_OPTIONS;
use risuko_core::settings::speed_limit;
use risuko_core::share_service::{generate_qr_matrix, parse_share_input, ResolvedShareSession};
use risuko_core::slsk_ops::PasswordStore;
use risuko_core::stats_timeline::StatsPreset;
use risuko_core::tasks::{DetailParts, TaskQuery};
use risuko_core::theme::contrast::{ink_on, legible, SHAPE, TEXT};
use risuko_core::theme::{
    ActiveColorScheme, BuiltInColorScheme, DarkColorScheme, LightColorScheme, PaletteSeed,
    SchemeName, SchemePolarity, CUSTOM_SCHEME_ID,
};
use risuko_core::RisukoCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(
    tag = "method",
    content = "params",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Call {
    GetConfig,
    SavePreference {
        patch: Value,
        #[serde(default)]
        skip_sync: bool,
    },
    GetI18nBundle {
        system_locale: String,
    },
    EngineVersion,
    Settings,
    SearchSettings {
        query: String,
    },
    ChangeSetting {
        key: String,
        text: String,
    },
    GenerateQr {
        content: String,
    },

    Palettes,
    SoulseekPassword {
        password: Option<String>,
    },
    ToggleEngineMode,
    SoulseekRescan,
    SyncTrackers {
        #[serde(default)]
        urls: Vec<String>,
    },

    ListTasks(TaskQuery),
    TaskDetail {
        gid: String,
    },
    TaskLink {
        gid: String,
    },
    MissedSchedules,
    ScheduledStarts,
    AddLinks {
        links: Vec<String>,
        #[serde(default)]
        names: Vec<String>,
        #[serde(default)]
        options: TaskOptions,
    },
    AddMirrors {
        links: Vec<String>,
        #[serde(default)]
        options: TaskOptions,
    },
    AddFiles {
        paths: Vec<String>,
        #[serde(default)]
        options: TaskOptions,
    },
    ResolveMagnet {
        link: String,
        #[serde(default)]
        options: TaskOptions,
    },
    ParseLinks {
        raw: String,
    },
    ParseCurl {
        raw: String,
    },
    BuildRenameOuts {
        count: usize,
        pattern: String,
    },
    PauseTasks {
        gids: Vec<String>,
    },
    ResumeTasks {
        gids: Vec<String>,
    },
    PauseAll,
    ResumeAll,
    RemoveTasks {
        gids: Vec<String>,
        #[serde(default)]
        delete_files: bool,
    },
    StopSeeding {
        gid: String,
    },
    RestartTask {
        gid: String,
    },
    CheckTaskFiles {
        gid: String,
    },
    ScheduleTask {
        gid: String,
        start_at: u64,
    },
    StartTaskNow {
        gid: String,
    },
    UpdateTask {
        gid: String,
        patch: TaskPatch,
    },
    ChangeTaskOptions {
        gid: String,
        options: TaskOptions,
    },
    RetryWithCookies {
        gid: String,
        payload: RetryWithCookiesPayload,
    },
    SkipCloudflareHost {
        host: String,
    },

    GetStatsTimeline {
        preset: String,
    },
    RunHealthChecks {
        categories: Option<Vec<String>>,
        #[serde(default)]
        slow_probes: bool,
        #[serde(default)]
        sleep_inhibit_active: bool,
    },
    ListLogFiles,
    ReadLogFile {
        name: String,
        levels: Option<Vec<String>>,
        search: Option<String>,
    },

    AuthSnapshot,
    RequestOtp {
        email: String,
    },
    VerifyOtp {
        email: String,
        code: String,
    },
    GithubOauthUrl,
    CompleteGithubLogin {
        code: String,
    },
    Logout,
    SyncNow {
        #[serde(default)]
        force_restore: bool,
    },

    ShareList,
    ShareStartSend {
        paths: Vec<String>,
    },
    ShareLookupCode {
        input: String,
    },
    ShareResolveId {
        share_id: String,
    },
    ShareStartReceive {
        session: ResolvedShareSession,
        dest_dir: PathBuf,
    },
    ShareCancel {
        id: String,
    },
    ShareRemove {
        id: String,
    },
    UsenetTestProfile {
        profile: UsenetProviderProfile,
        #[serde(default)]
        username: String,
        #[serde(default)]
        password: String,
    },
    ResetSession,
    RestartEngine,
    StopEngine,
}

#[derive(Serialize)]
struct Language {
    tag: &'static str,
    label: &'static str,
}

#[derive(Serialize)]
struct Texts {
    locale: &'static str,
    rtl: bool,
    strings: HashMap<String, String>,
    locales: Vec<Language>,
}

type Answer = Result<Value, String>;

fn answer(value: impl Serialize) -> Answer {
    serde_json::to_value(value).map_err(|error| error.to_string())
}

fn texts(core: &RisukoCore, system_locale: &str) -> Texts {
    if !system_locale.trim().is_empty() {
        risuko_core::i18n::set_system_locale_hint(system_locale);
        core.refresh_i18n();
    }
    let i18n = core.i18n();
    let languages = AVAILABLE_LOCALES.iter().map(|locale| Language {
        tag: locale.tag,
        label: locale.native_label,
    });
    Texts {
        locale: i18n.locale(),
        rtl: i18n.is_rtl(),
        strings: i18n.export_bundle(),
        locales: languages.collect(),
    }
}

fn seed(seed: PaletteSeed) -> Value {
    let accent = legible(seed.primary, seed.bg, TEXT);
    let danger = legible(seed.danger, seed.bg, TEXT);
    json!({
        "bg": seed.bg,
        "surface1": seed.surface_1,
        "surface2": seed.surface_2,
        "line": seed.border_strong_rgba,
        "text1": seed.text_1,
        "text2": seed.text_2,
        "text3": seed.faint_text(),
        "accent": accent,
        "onAccent": ink_on(accent, seed.on_accent, TEXT),
        "danger": danger,
        "onDanger": ink_on(danger, seed.danger_fg, TEXT),
        "success": legible(seed.success, seed.bg, SHAPE),
        "warning": legible(seed.warning, seed.bg, SHAPE),
        "download": seed.chart_download,
        "upload": seed.chart_upload,
    })
}

fn choice(id: &str, name: SchemeName, scheme: ActiveColorScheme) -> Value {
    let name = match name {
        SchemeName::Proper(name) | SchemeName::Localized(name) => name,
    };
    let colors = scheme.seed();
    json!({ "id": id, "name": name, "bg": colors.bg, "accent": colors.primary })
}

// The colours in use and the schemes to pick from, for light and for dark
fn palettes(config: &Value) -> Value {
    let side = |polarity: SchemePolarity, built_in: &[BuiltInColorScheme]| {
        let mut choices: Vec<Value> = built_in
            .iter()
            .map(|scheme| choice(scheme.id(), scheme.name(), (*scheme).into()))
            .collect();
        let active = polarity.active_from_config(config);
        if polarity.has_saved_custom(config) || matches!(active, ActiveColorScheme::Custom(_)) {
            let custom = ActiveColorScheme::Custom(polarity.custom_from_config(config));
            let name = SchemeName::Localized("preferences.color-scheme-custom");
            choices.push(choice(CUSTOM_SCHEME_ID, name, custom));
        }
        let selected = match active {
            ActiveColorScheme::Light(scheme) => scheme.id(),
            ActiveColorScheme::Dark(scheme) => scheme.id(),
            ActiveColorScheme::Custom(_) => CUSTOM_SCHEME_ID,
        };
        json!({ "selected": selected, "colors": seed(active.seed()), "choices": choices })
    };
    let light = LightColorScheme::ALL.map(BuiltInColorScheme::Light);
    let dark = DarkColorScheme::ALL.map(BuiltInColorScheme::Dark);
    json!({
        "light": side(SchemePolarity::Light, &light),
        "dark": side(SchemePolarity::Dark, &dark),
    })
}

impl Call {
    pub async fn run(self, core: &Arc<RisukoCore>) -> Answer {
        match self {
            Self::GetConfig => {
                let mut config = core.get_config()?;
                config["speed-limit"] = json!(speed_limit(&config));
                Ok(config)
            }
            Self::SavePreference { patch, skip_sync } => {
                answer(core.save_preference(patch, skip_sync).await?)
            }
            Self::GetI18nBundle { system_locale } => answer(texts(core, &system_locale)),
            Self::EngineVersion => Ok(core.engine_version()),
            Self::Settings => answer(core.settings()?),
            Self::SearchSettings { query } => answer(core.search_settings(&query)),
            Self::ChangeSetting { key, text } => answer(core.change_setting(&key, &text).await?),
            Self::GenerateQr { content } => answer(generate_qr_matrix(&content)?),
            Self::Palettes => answer(palettes(&core.get_config()?)),
            Self::SoulseekPassword { password } => match password {
                Some(password) => {
                    let store = core.slsk_save_password(&password).await?;
                    answer(store == PasswordStore::File)
                }
                None => answer(core.slsk_forget_password().await?),
            },
            Self::SoulseekRescan => answer(core.slsk_rescan().await?.shared_line(&core.i18n())),
            Self::ToggleEngineMode => answer(core.toggle_engine_mode().await?),
            Self::SyncTrackers { urls } => {
                let known = TRACKER_SOURCE_OPTIONS.iter().take(2);
                let urls = match urls.is_empty() {
                    true => known.map(|source| source.url.to_string()).collect(),
                    false => urls,
                };
                answer(core.sync_trackers(urls).await?)
            }

            Self::ListTasks(query) => answer(core.list_tasks(&query).await?),
            Self::TaskDetail { gid } => answer(core.task_detail(&gid, DetailParts::ALL).await?),
            Self::TaskLink { gid } => answer(core.task_link(&gid).await?),
            Self::MissedSchedules => answer(core.missed_schedules().await?),
            Self::ScheduledStarts => answer(core.scheduled_starts().await?),
            Self::AddLinks {
                links,
                names,
                options,
            } => answer(core.add_links(links, &names, options).await?),
            Self::AddMirrors { links, options } => answer(core.add_mirrors(links, options).await?),
            Self::AddFiles { paths, options } => answer(core.add_files(paths, options).await?),
            Self::ResolveMagnet { link, options } => {
                answer(core.resolve_magnet(&link, options).await?)
            }
            Self::ParseLinks { raw } => answer(split_task_links_with_renames(&raw)),
            Self::ParseCurl { raw } => answer(parse_curl_command(&raw)),
            Self::BuildRenameOuts { count, pattern } => answer(build_outs(count, &pattern)),
            Self::PauseTasks { gids } => answer(core.pause_tasks(&gids).await?),
            Self::ResumeTasks { gids } => answer(core.resume_tasks(&gids).await?),
            Self::PauseAll => answer(core.pause_all().await?),
            Self::ResumeAll => answer(core.resume_all().await?),
            Self::RemoveTasks { gids, delete_files } => {
                answer(core.remove_tasks(&gids, delete_files).await?)
            }
            Self::StopSeeding { gid } => answer(core.stop_seeding(&gid).await?),
            Self::RestartTask { gid } => answer(core.restart_task(&gid).await?),
            Self::CheckTaskFiles { gid } => answer(core.check_task_files(&gid).await?),
            Self::ScheduleTask { gid, start_at } => {
                answer(core.schedule_task(&gid, start_at).await?)
            }
            Self::StartTaskNow { gid } => answer(core.start_task_now(&gid).await?),
            Self::UpdateTask { gid, patch } => answer(core.update_task(&gid, patch).await?),
            Self::ChangeTaskOptions { gid, options } => {
                answer(core.change_task_options(&gid, options).await?)
            }
            Self::RetryWithCookies { gid, payload } => {
                answer(core.retry_with_cookies(&gid, payload).await?)
            }
            Self::SkipCloudflareHost { host } => {
                core.policies.skip_cloudflare_host(&host);
                answer(())
            }

            Self::GetStatsTimeline { preset } => {
                let preset = StatsPreset::from_tag(&preset);
                answer(core.get_stats_timeline(preset).await?)
            }
            Self::RunHealthChecks {
                categories,
                slow_probes,
                sleep_inhibit_active,
            } => {
                let phone = HealthPlatformContext {
                    autostart_enabled: None,
                    sleep_inhibit_active,
                    vault_enabled: false,
                };
                let checks = core.run_health_checks(categories.as_deref(), slow_probes, phone);
                answer(checks.await?)
            }
            Self::ListLogFiles => answer(core.list_log_files()?),
            Self::ReadLogFile {
                name,
                levels,
                search,
            } => {
                let log = core.read_log_file(&name, levels.as_deref(), search.as_deref())?;
                let mut log = answer(log)?;
                let entries = log.get_mut("entries").and_then(Value::as_array_mut);
                for entry in entries.into_iter().flatten() {
                    if let Some(entry) = entry.as_object_mut() {
                        entry.remove("raw");
                    }
                }
                Ok(log)
            }

            Self::AuthSnapshot => answer(core.auth_snapshot()),
            Self::RequestOtp { email } => answer(core.request_otp(&email).await?),
            Self::VerifyOtp { email, code } => answer(core.verify_otp(&email, &code).await?),
            Self::GithubOauthUrl => answer(core.github_oauth_url()),
            Self::CompleteGithubLogin { code } => answer(core.complete_github_login(&code).await),
            Self::Logout => answer(core.logout().await?),
            Self::SyncNow { force_restore } => answer(core.sync_now(force_restore).await?),

            Self::ShareList => answer(core.share_list()),
            Self::ShareStartSend { paths } => {
                let paths = paths.into_iter().map(PathBuf::from).collect();
                answer(core.share_start_send(paths).await?)
            }
            Self::ShareLookupCode { input } => {
                answer(core.share_lookup_code(&parse_share_input(&input)).await?)
            }
            Self::ShareResolveId { share_id } => answer(core.share_resolve_id(&share_id).await?),
            Self::ShareStartReceive { session, dest_dir } => {
                answer(core.share_start_receive(session, dest_dir).await?)
            }
            Self::ShareCancel { id } => answer(core.share_cancel(&id).await?),
            Self::ShareRemove { id } => {
                core.share_remove(&id);
                answer(())
            }

            Self::UsenetTestProfile {
                profile,
                username,
                password,
            } => {
                let given = |text: String| Some(text).filter(|text| !text.is_empty());
                let login = UsenetCredentials {
                    username: given(username),
                    password: given(password),
                };
                let has_login = login.username.is_some() || login.password.is_some();
                let tested = core.usenet_test_profile(profile, has_login.then_some(login));
                answer(tested.await?)
            }
            Self::ResetSession => answer(core.reset_session().await?),
            Self::RestartEngine => answer(core.restart_engine().await?),
            Self::StopEngine => answer(core.stop_engine().await?),
        }
    }

    pub fn paths_mut(&mut self) -> Option<&mut Vec<String>> {
        match self {
            Self::AddFiles { paths, .. } | Self::ShareStartSend { paths } => Some(paths),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use risuko_core::paths::AppPaths;
    use serde_json::json;

    fn call(core: &Arc<RisukoCore>, request: Value) -> Answer {
        let call: Call = serde_json::from_value(request).map_err(|error| error.to_string())?;
        core.runtime_handle().block_on(call.run(core))
    }

    #[test]
    fn calls_reach_the_core_and_answer_in_json() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(tmp.path().to_path_buf());
        let core = RisukoCore::boot_with_paths(paths, false).unwrap();
        let logs = tmp.path().join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("risuko.log"), "a plain line\n").unwrap();

        assert!(call(&core, json!({ "method": "get_config" }))
            .unwrap()
            .is_object());
        let texts = json!({ "method": "get_i18n_bundle", "params": { "systemLocale": "ar" } });
        let texts = call(&core, texts).unwrap();
        assert_eq!(
            (&texts["locale"], &texts["rtl"]),
            (&json!("ar"), &json!(true))
        );
        let search = json!({ "method": "search_settings", "params": { "query": "proxy" } });
        assert_ne!(call(&core, search).unwrap(), json!([]));
        let log = json!({ "method": "read_log_file", "params": { "name": "risuko.log" } });
        let entry = &call(&core, log).unwrap()["entries"][0];
        assert_eq!(entry["message"], "a plain line");
        assert!(entry.get("raw").is_none(), "each line is sent once");

        assert!(call(&core, json!({ "method": "no_such_call" })).is_err());
        let list = json!({ "method": "list_tasks", "params": { "view": "active" } });
        assert_eq!(call(&core, list.clone()), Err("Engine not running".into()));
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        core.runtime_handle().block_on(async {
            let port = json!({ "rpc-listen-port": port });
            core.save_preference(port, true).await.unwrap();
            core.start_engine().await.unwrap();
        });
        assert_eq!(call(&core, list).unwrap()["tasks"], json!([]));
        let check = json!({ "method": "check_task_files", "params": { "gid": "none" } });
        assert_eq!(
            call(&core, check),
            Err("Torrent task none not found".into())
        );
        call(&core, json!({ "method": "stop_engine" })).unwrap();
    }
}
