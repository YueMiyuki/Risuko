use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputContentType, InputEvent, InputState, TextareaState};
use gpui_kit::component::select::{Select, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{h_flex, v_flex, Icon, IndexPath, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, App, AppContext as _, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use risuko_core::config_keys::all_sync_category_ids;
use risuko_core::engine::upload::{
    FtpConfig, PostUploadAction, S3Config, SftpConfig, SinkConfig, UploadRule, UploadSinkRecord,
    WebdavConfig,
};
use risuko_core::engine::usenet::UsenetProviderProfile;
use risuko_core::i18n::{I18n, AVAILABLE_LOCALES};
use risuko_core::preferences::{DOH_PROVIDERS, TRACKER_SOURCE_OPTIONS};
use risuko_core::search_index::PreferenceTab;
use risuko_core::utils::format::build_rpc_url;
use risuko_core::utils::speed_limit::EngineMode;
use risuko_core::RisukoCore;
use serde_json::{json, Map, Value};

use crate::shell::protocol_handlers::{self, DefaultProtocolClients};
use crate::shell::{os_services, ShellBus, ShellCommand};

use super::motion::{mo_enter, page_swap, EnterPreset};
use super::theme::{apply_risuko_theme, font_family_for_pref, font_size_for_pref, RisukoPalette};
use super::toast::{self, spawn_core, spawn_core_result};
use super::widgets::{
    card_box, chip_btn, field_box, field_label, page_header, pill_badge, segmented_tabs,
    status_banner, BtnSize, IconBtn, SegTabItem, UiBtn,
};
use super::{
    control_input, control_textarea, header_value, prompt_directory, search_input, BoxUiAction,
    Choice,
};

const APP_RESTART_KEYS: &[&str] = &["log-dir-override", "log-level", "hide-app-menu"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreferenceApplyEffect {
    Live,
    EngineRestarted,
    AppRestartRequired,
}

pub fn classify_preference_effect(
    prev: &Value,
    patch: &Value,
    engine_restarted: bool,
) -> PreferenceApplyEffect {
    let needs_app_restart = patch.as_object().is_some_and(|map| {
        map.iter()
            .any(|(k, next)| APP_RESTART_KEYS.contains(&k.as_str()) && prev.get(k) != Some(next))
    });
    if needs_app_restart {
        PreferenceApplyEffect::AppRestartRequired
    } else if engine_restarted {
        PreferenceApplyEffect::EngineRestarted
    } else {
        PreferenceApplyEffect::Live
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrefField {
    Dir,
    Proxy,
    P2pProxy,
    DohUrl,
    RpcPort,
    RpcSecret,
    PbhPort,
    PbhSecret,
    DlLimit,
    UlLimit,
    MaxConcurrent,
    Split,
    BtPort,
    DhtPort,
    Ed2kPort,
    SeedRatio,
    SeedTime,
    CookieUrl,
    SyncServer,
    ScriptCmd,
    ScriptArgs,
}

enum FieldSource {
    Key(&'static str),
    ProxyHttpServer,
    ProxyP2pServer,
    Ephemeral,
}

struct FieldSpec {
    field: PrefField,
    source: FieldSource,
    placeholder: &'static str,
    save_in_footer: bool,
}

const FIELD_SPECS: &[FieldSpec] = &[
    FieldSpec {
        field: PrefField::Dir,
        source: FieldSource::Key("dir"),
        placeholder: "/Downloads",
        save_in_footer: true,
    },
    FieldSpec {
        field: PrefField::Proxy,
        source: FieldSource::ProxyHttpServer,
        placeholder: "http://127.0.0.1:7890",
        save_in_footer: false,
    },
    FieldSpec {
        field: PrefField::P2pProxy,
        source: FieldSource::ProxyP2pServer,
        placeholder: "socks5://127.0.0.1:1080",
        save_in_footer: false,
    },
    FieldSpec {
        field: PrefField::DohUrl,
        source: FieldSource::Key("doh-url"),
        placeholder: "https://cloudflare-dns.com/dns-query",
        save_in_footer: true,
    },
    FieldSpec {
        field: PrefField::RpcPort,
        source: FieldSource::Key("rpc-listen-port"),
        placeholder: "16800",
        save_in_footer: true,
    },
    FieldSpec {
        field: PrefField::RpcSecret,
        source: FieldSource::Key("rpc-secret"),
        placeholder: "",
        save_in_footer: true,
    },
    FieldSpec {
        field: PrefField::PbhPort,
        source: FieldSource::Key("pbh-listen-port"),
        placeholder: "16801",
        save_in_footer: true,
    },
    FieldSpec {
        field: PrefField::PbhSecret,
        source: FieldSource::Key("pbh-rpc-secret"),
        placeholder: "",
        save_in_footer: true,
    },
    FieldSpec {
        field: PrefField::DlLimit,
        source: FieldSource::Key("max-overall-download-limit"),
        placeholder: "0",
        save_in_footer: true,
    },
    FieldSpec {
        field: PrefField::UlLimit,
        source: FieldSource::Key("max-overall-upload-limit"),
        placeholder: "0",
        save_in_footer: true,
    },
    FieldSpec {
        field: PrefField::MaxConcurrent,
        source: FieldSource::Key("max-concurrent-downloads"),
        placeholder: "5",
        save_in_footer: true,
    },
    FieldSpec {
        field: PrefField::Split,
        source: FieldSource::Key("split"),
        placeholder: "16",
        save_in_footer: true,
    },
    FieldSpec {
        field: PrefField::BtPort,
        source: FieldSource::Key("listen-port"),
        placeholder: "21301",
        save_in_footer: true,
    },
    FieldSpec {
        field: PrefField::DhtPort,
        source: FieldSource::Key("dht-listen-port"),
        placeholder: "26701",
        save_in_footer: true,
    },
    FieldSpec {
        field: PrefField::Ed2kPort,
        source: FieldSource::Key("ed2k-port"),
        placeholder: "4662",
        save_in_footer: true,
    },
    FieldSpec {
        field: PrefField::SeedRatio,
        source: FieldSource::Key("seed-ratio"),
        placeholder: "2.0",
        save_in_footer: true,
    },
    FieldSpec {
        field: PrefField::SeedTime,
        source: FieldSource::Key("seed-time"),
        placeholder: "2880",
        save_in_footer: true,
    },
    FieldSpec {
        field: PrefField::CookieUrl,
        source: FieldSource::Ephemeral,
        placeholder: "https://example.com",
        save_in_footer: false,
    },
    FieldSpec {
        field: PrefField::SyncServer,
        source: FieldSource::Key("cloud-sync-server-url"),
        placeholder: "https://api.risuko.app",
        save_in_footer: false,
    },
    FieldSpec {
        field: PrefField::ScriptCmd,
        source: FieldSource::Key("completion-script-command"),
        placeholder: "/usr/local/bin/notify.sh",
        save_in_footer: true,
    },
    FieldSpec {
        field: PrefField::ScriptArgs,
        source: FieldSource::Key("completion-script-args"),
        placeholder: "--path {path} --status {status}",
        save_in_footer: true,
    },
];

struct ToggleSpec {
    id: &'static str,
    key: &'static str,
    label_key: &'static str,
    desc_key: Option<&'static str>,
    default: bool,
}

const fn toggle(
    id: &'static str,
    key: &'static str,
    label_key: &'static str,
    desc_key: Option<&'static str>,
    default: bool,
) -> ToggleSpec {
    ToggleSpec {
        id,
        key,
        label_key,
        desc_key,
        default,
    }
}

const BT_TOGGLES: &[ToggleSpec] = &[
    toggle(
        "sw-bt-meta",
        "bt-save-metadata",
        "preferences.bt-save-metadata",
        None,
        true,
    ),
    toggle(
        "sw-bt-subfolder",
        "bt-create-subfolder",
        "preferences.bt-create-subfolder",
        Some("preferences.bt-create-subfolder-tips"),
        true,
    ),
    toggle(
        "sw-bt-enc",
        "bt-force-encryption",
        "preferences.bt-force-encryption",
        None,
        false,
    ),
    toggle(
        "sw-keep-seeding",
        "keep-seeding",
        "preferences.keep-seeding",
        None,
        false,
    ),
];

const TASK_MGMT_TOGGLES: &[ToggleSpec] = &[
    toggle(
        "sw-auto-retry",
        "auto-retry",
        "preferences.auto-retry",
        None,
        true,
    ),
    toggle(
        "sw-low-speed",
        "auto-detect-low-speed-tasks",
        "preferences.auto-detect-low-speed-tasks",
        Some("preferences.auto-detect-low-speed-tasks-tips"),
        false,
    ),
    toggle(
        "sw-new-show-dl",
        "new-task-show-downloading",
        "preferences.new-task-show-downloading",
        None,
        true,
    ),
    toggle(
        "sw-no-confirm-del",
        "no-confirm-before-delete-task",
        "preferences.no-confirm-before-delete-task",
        None,
        false,
    ),
    toggle(
        "sw-notify",
        "task-notification",
        "preferences.task-completed-notify",
        None,
        true,
    ),
    toggle(
        "sw-clip",
        "clipboard-watch",
        "preferences.clipboard-watch",
        Some("preferences.clipboard-watch-tips"),
        false,
    ),
    toggle(
        "sw-prevent-sleep",
        "prevent-sleep-while-downloading",
        "preferences.prevent-sleep-while-downloading",
        Some("preferences.prevent-sleep-while-downloading-tips"),
        false,
    ),
    toggle(
        "sw-shutdown-done",
        "shutdown-when-complete",
        "preferences.shutdown-when-complete",
        Some("preferences.shutdown-when-complete-tips"),
        false,
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SinkKindChoice {
    Webdav,
    S3,
    Sftp,
    Ftp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UsenetSecurity {
    ImplicitTls,
    StartTls,
    Plain,
}

impl UsenetSecurity {
    fn as_str(self) -> &'static str {
        match self {
            Self::ImplicitTls => "implicit-tls",
            Self::StartTls => "starttls",
            Self::Plain => "plain",
        }
    }

    fn label_key(self) -> &'static str {
        match self {
            Self::ImplicitTls => "preferences.usenet-tls",
            Self::StartTls => "preferences.usenet-starttls",
            Self::Plain => "preferences.usenet-plain",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrefConfirmAction {
    ResetSession,
    FactoryReset,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PrefBusy {
    Idle,
    Saving,
    SyncTrackers,
    Reset(PrefConfirmAction),
    CloudPush,
    CloudPull,
    TestUsenet(String),
    SaveUsenet,
    RemoveUsenet(String),
    TestSink(String),
    ImportCookie(String),
}

struct ProxyTextSnapshot {
    http_server: String,
    http_bypass: String,
    p2p_server: String,
    p2p_bypass: String,
}

enum ProxyChange {
    HttpEnable(bool),
    P2pEnable(bool),
    HttpScope { id: &'static str, enabled: bool },
}

enum PendingPatch {
    Raw(Value),
    Proxy {
        change: ProxyChange,
        text: ProxyTextSnapshot,
    },
    SyncCategory {
        id: String,
        enabled: bool,
    },
}

struct PatchSaveOutcome {
    patch: Value,
    result: Result<PreferenceApplyEffect, String>,
    relaunch_now: bool,
}

struct QueuedPatchRequest {
    item: PendingPatch,
    shell_bus: Option<ShellBus>,
    reply: futures_channel::oneshot::Sender<PatchSaveOutcome>,
}

struct PrefSaveWorker {
    tx: tokio::sync::mpsc::UnboundedSender<QueuedPatchRequest>,
}

impl gpui_kit::Global for PrefSaveWorker {}

fn apply_proxy_change(config: &Value, change: ProxyChange, text: ProxyTextSnapshot) -> Value {
    let mut root =
        risuko_engine::config::normalize_proxy_config(config.get("proxy").unwrap_or(&Value::Null))
            .as_object()
            .cloned()
            .unwrap_or_default();
    let mut http = root
        .get("http")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut p2p = root
        .get("p2p")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    http.insert("server".into(), Value::String(text.http_server));
    http.insert("bypass".into(), Value::String(text.http_bypass));
    p2p.insert("server".into(), Value::String(text.p2p_server));
    p2p.insert("bypass".into(), Value::String(text.p2p_bypass));
    match change {
        ProxyChange::HttpEnable(en) => {
            http.insert("enable".into(), Value::Bool(en));
        }
        ProxyChange::P2pEnable(en) => {
            p2p.insert("enable".into(), Value::Bool(en));
        }
        ProxyChange::HttpScope { id, enabled } => {
            let mut scopes: BTreeSet<String> = http
                .get("scope")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if enabled {
                scopes.insert(id.to_string());
            } else {
                scopes.remove(id);
            }
            http.insert(
                "scope".into(),
                Value::Array(scopes.into_iter().map(Value::String).collect()),
            );
        }
    }
    root.insert("http".into(), Value::Object(http));
    root.insert("p2p".into(), Value::Object(p2p));
    json!({ "proxy": Value::Object(root) })
}

fn apply_sync_category_change(config: &Value, id: String, enabled: bool) -> Value {
    let all_cats = all_sync_category_ids();
    let mut selected: BTreeSet<String> = config
        .get("cloud-sync-categories")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_else(|| all_cats.into_iter().collect());
    if enabled {
        selected.insert(id);
    } else {
        selected.remove(&id);
    }
    json!({ "cloud-sync-categories": selected.into_iter().collect::<Vec<_>>() })
}

fn resolve_patch_against_config(config: &Value, item: PendingPatch) -> Value {
    match item {
        PendingPatch::Raw(patch) => patch,
        PendingPatch::Proxy { change, text } => apply_proxy_change(config, change, text),
        PendingPatch::SyncCategory { id, enabled } => {
            apply_sync_category_change(config, id, enabled)
        }
    }
}

fn spawn_pref_save_worker(
    core: Arc<RisukoCore>,
) -> tokio::sync::mpsc::UnboundedSender<QueuedPatchRequest> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<QueuedPatchRequest>();
    core.runtime_handle().spawn(async move {
        let mut restart_pending: Option<Option<ShellBus>> = None;
        let mut next = rx.recv().await;
        while let Some(req) = next {
            let prev = core.get_config().unwrap_or_else(|_| json!({}));
            let patch = resolve_patch_against_config(&prev, req.item);
            let effect_res = core
                .save_preference(patch.clone(), false)
                .await
                .map(|restarted| classify_preference_effect(&prev, &patch, restarted));
            if matches!(effect_res, Ok(PreferenceApplyEffect::AppRestartRequired)) {
                restart_pending = Some(req.shell_bus.clone());
            }
            next = rx.try_recv().ok();
            let relaunch_bus = if next.is_none() {
                restart_pending.take()
            } else {
                None
            };
            let relaunch_now = relaunch_bus.is_some();
            if req
                .reply
                .send(PatchSaveOutcome {
                    patch,
                    result: effect_res,
                    relaunch_now,
                })
                .is_err()
            {
                if let Some(Some(bus)) = relaunch_bus {
                    bus.send(ShellCommand::RestartApp);
                }
            }
            if next.is_none() {
                next = rx.recv().await;
            }
        }
    });
    tx
}

struct UsenetForm {
    gen: u64,
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    pass: Entity<InputState>,
    security: UsenetSecurity,
}

impl UsenetForm {
    fn new(gen: u64, t: &I18n, window: &mut Window, cx: &mut App) -> Self {
        let port = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("563");
            s.set_value("563", window, cx);
            s
        });
        Self {
            gen,
            name: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t.t("preferences.usenet-profile-name-placeholder"))
            }),
            host: cx.new(|cx| InputState::new(window, cx).placeholder("news.example.com")),
            port,
            user: cx.new(|cx| {
                InputState::new(window, cx).placeholder(t.t("preferences.usenet-username"))
            }),
            pass: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t.t("preferences.usenet-password"))
                    .masked(true)
            }),
            security: UsenetSecurity::ImplicitTls,
        }
    }
}

struct SinkForm {
    kind: SinkKindChoice,
    label: Entity<InputState>,
    endpoint: Entity<InputState>,
    bucket: Entity<InputState>,
    user: Entity<InputState>,
    pass: Entity<InputState>,
}

impl SinkForm {
    fn new(t: &I18n, window: &mut Window, cx: &mut App) -> Self {
        Self {
            kind: SinkKindChoice::Webdav,
            label: cx.new(|cx| {
                InputState::new(window, cx).placeholder(t.t("cloudSinks.labelPlaceholder"))
            }),
            endpoint: cx
                .new(|cx| InputState::new(window, cx).placeholder("https://dav.example.com/")),
            bucket: cx.new(|cx| InputState::new(window, cx).placeholder("my-bucket")),
            user: cx.new(|cx| InputState::new(window, cx).placeholder(t.t("cloudSinks.username"))),
            pass: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t.t("cloudSinks.password"))
                    .masked(true)
            }),
        }
    }
}

struct CookieBrowser {
    id: String,
    name: String,
}

fn tab_from_name(name: &str) -> PreferenceTab {
    match name.trim().to_ascii_lowercase().as_str() {
        "appearance" | "theme" | "typography" | "list" | "window" => PreferenceTab::Appearance,
        "advanced" | "proxy" | "doh" | "trackers" | "ed2k" | "ftp" | "rpc" | "ports"
        | "protocols" | "http" | "script" | "developer" => PreferenceTab::Advanced,
        "usenet" => PreferenceTab::Usenet,
        "cloud-sinks" | "cloudsinks" | "sinks" => PreferenceTab::CloudSinks,
        "sync" | "cloud-sync" | "cloudsync" => PreferenceTab::Sync,
        s if s.starts_with("rpc-")
            || s.starts_with("pbh-")
            || s.starts_with("proxy")
            || s.starts_with("doh")
            || s.starts_with("completion-script") =>
        {
            PreferenceTab::Advanced
        }
        _ => PreferenceTab::Basic,
    }
}

fn tab_meta(tab: PreferenceTab) -> (&'static str, &'static str) {
    match tab {
        PreferenceTab::Basic => ("pref-tab-basic", "preferences.basic"),
        PreferenceTab::Appearance => ("pref-tab-appearance", "preferences.appearance"),
        PreferenceTab::Advanced => ("pref-tab-advanced", "preferences.advanced"),
        PreferenceTab::Usenet => ("pref-tab-usenet", "preferences.usenet"),
        PreferenceTab::CloudSinks => ("pref-tab-sinks", "preferences.cloudSinks"),
        PreferenceTab::Sync => ("pref-tab-sync", "subnav.sync"),
    }
}

const ALL_TABS: [PreferenceTab; 6] = [
    PreferenceTab::Basic,
    PreferenceTab::Appearance,
    PreferenceTab::Advanced,
    PreferenceTab::Usenet,
    PreferenceTab::CloudSinks,
    PreferenceTab::Sync,
];

pub struct PreferencesView {
    core: Arc<RisukoCore>,
    tab: PreferenceTab,
    config: Value,
    search_input: Entity<InputState>,
    fields: Vec<(PrefField, Entity<InputState>)>,
    no_proxy_input: Entity<TextareaState>,
    p2p_no_proxy_input: Entity<TextareaState>,
    bt_tracker_input: Entity<TextareaState>,
    ua_input: Entity<TextareaState>,
    rpc_host: Entity<SelectState<Vec<Choice<String>>>>,
    usenet_form: Option<UsenetForm>,
    usenet_form_seq: u64,
    sink_form: Option<SinkForm>,
    autostart_enabled: bool,
    protocols: DefaultProtocolClients,
    cookie_browsers: Vec<CookieBrowser>,
    upload_sinks: Vec<UploadSinkRecord>,
    default_sink_id: Option<String>,
    upload_rules: Vec<UploadRule>,
    upload_jobs_count: usize,
    confirm_action: Option<PrefConfirmAction>,
    busy: PrefBusy,
    in_flight_saves: usize,
    on_config_changed: BoxUiAction,
    on_open_login: BoxUiAction,
}

impl PreferencesView {
    pub fn new(
        core: Arc<RisukoCore>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_config_changed: impl Fn(&mut Window, &mut App) + 'static,
        on_open_login: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let config = core.get_config().unwrap_or_else(|_| json!({}));
        let t = core.i18n();
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t.t("preferences.search-placeholder"))
        });
        cx.subscribe(&search_input, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        let fields = FIELD_SPECS
            .iter()
            .map(|spec| {
                let ph = spec.placeholder.to_string();
                let masked = matches!(spec.field, PrefField::RpcSecret | PrefField::PbhSecret);
                let ent = cx.new(|cx| {
                    let s = InputState::new(window, cx).placeholder(ph);
                    if masked {
                        s.masked(true)
                    } else {
                        s
                    }
                });
                (spec.field, ent)
            })
            .collect();
        let bypass_hint = t.t("preferences.proxy-bypass-input-tips");
        let no_proxy_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(2)
                .placeholder(bypass_hint.clone())
        });
        let p2p_no_proxy_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(2)
                .placeholder(bypass_hint)
        });
        let bt_tracker_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .placeholder(t.t("preferences.bt-tracker-input-tips"))
        });
        let ua_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(2)
                .placeholder("User-Agent")
        });
        let rpc_host = Self::rpc_host_select(&config, &t, window, cx);
        let autostart_enabled = config
            .get("open-at-login")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut view = Self {
            core,
            tab: PreferenceTab::Basic,
            config,
            search_input,
            fields,
            no_proxy_input,
            p2p_no_proxy_input,
            bt_tracker_input,
            ua_input,
            rpc_host,
            usenet_form: None,
            usenet_form_seq: 0,
            sink_form: None,
            autostart_enabled,
            protocols: DefaultProtocolClients {
                supported: false,
                groups: BTreeMap::new(),
            },
            cookie_browsers: Vec::new(),
            upload_sinks: Vec::new(),
            default_sink_id: None,
            upload_rules: Vec::new(),
            upload_jobs_count: 0,
            confirm_action: None,
            busy: PrefBusy::Idle,
            in_flight_saves: 0,
            on_config_changed: Box::new(on_config_changed),
            on_open_login: Box::new(on_open_login),
        };
        view.sync_fields_from_config(window, cx);
        view.load_async_metadata(window, cx);
        view
    }

    pub fn open_tab(&mut self, name: &str, cx: &mut Context<Self>) {
        self.tab = tab_from_name(name);
        cx.notify();
    }

    fn field(&self, target: PrefField) -> &Entity<InputState> {
        self.fields
            .iter()
            .find_map(|(f, ent)| (*f == target).then_some(ent))
            .unwrap_or(&self.search_input)
    }

    fn field_val(&self, target: PrefField, cx: &App) -> String {
        self.field(target).read(cx).value().to_string()
    }

    fn cfg_bool(&self, key: &str, default: bool) -> bool {
        self.config
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(default)
    }

    fn cfg_str(&self, key: &str, default: &str) -> String {
        self.config
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or(default)
            .to_string()
    }

    fn cfg_i64(&self, key: &str, default: i64) -> i64 {
        self.config
            .get(key)
            .and_then(Value::as_i64)
            .unwrap_or(default)
    }

    fn cfg_input_str(&self, key: &str) -> String {
        match self.config.get(key) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        }
    }

    fn normalized_proxy(&self) -> Value {
        risuko_engine::config::normalize_proxy_config(
            self.config.get("proxy").unwrap_or(&Value::Null),
        )
    }

    fn build_updated_proxy(
        &self,
        http_enable: Option<bool>,
        p2p_enable: Option<bool>,
        http_scope: Option<Vec<String>>,
        cx: &App,
    ) -> Value {
        let mut root = self
            .normalized_proxy()
            .as_object()
            .cloned()
            .unwrap_or_default();
        let mut http = root
            .get("http")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(en) = http_enable {
            http.insert("enable".into(), Value::Bool(en));
        }
        http.insert(
            "server".into(),
            Value::String(self.field_val(PrefField::Proxy, cx).trim().to_string()),
        );
        http.insert(
            "bypass".into(),
            Value::String(self.no_proxy_input.read(cx).value().trim().to_string()),
        );
        if let Some(scopes) = http_scope {
            http.insert(
                "scope".into(),
                Value::Array(scopes.into_iter().map(Value::String).collect()),
            );
        }
        root.insert("http".into(), Value::Object(http));

        let mut p2p = root
            .get("p2p")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(en) = p2p_enable {
            p2p.insert("enable".into(), Value::Bool(en));
        }
        p2p.insert(
            "server".into(),
            Value::String(self.field_val(PrefField::P2pProxy, cx).trim().to_string()),
        );
        p2p.insert(
            "bypass".into(),
            Value::String(self.p2p_no_proxy_input.read(cx).value().trim().to_string()),
        );
        root.insert("p2p".into(), Value::Object(p2p));
        Value::Object(root)
    }

    fn rpc_host_select(
        cfg: &Value,
        t: &I18n,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SelectState<Vec<Choice<String>>>> {
        let host = cfg["rpc-host"].as_str().unwrap_or("127.0.0.1");
        let mut hosts = vec![
            Choice(t.t("preferences.rpc-host-local"), "127.0.0.1".into()),
            Choice(t.t("preferences.rpc-host-all"), "0.0.0.0".into()),
        ];
        let index = hosts
            .iter()
            .position(|choice| choice.1 == host)
            .unwrap_or_else(|| {
                hosts.push(Choice(
                    t.t_args("preferences.rpc-host-custom", &[("host", host)]),
                    host.to_owned(),
                ));
                hosts.len() - 1
            });
        let select =
            cx.new(|cx| SelectState::new(hosts, Some(IndexPath::default().row(index)), window, cx));
        cx.observe(&select, |_, _, cx| cx.notify()).detach();
        select
    }

    fn sync_fields_from_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profiles = risuko_engine::config::proxy_profiles(&self.normalized_proxy());
        let http = profiles.http.unwrap_or_default();
        let p2p = profiles.p2p.unwrap_or_default();
        for spec in FIELD_SPECS {
            let val = match spec.source {
                FieldSource::Key(k) => self.cfg_input_str(k),
                FieldSource::ProxyHttpServer => {
                    first_non_empty(http.server.clone(), self.cfg_input_str("all-proxy"))
                }
                FieldSource::ProxyP2pServer => {
                    first_non_empty(p2p.server.clone(), self.cfg_input_str("p2p-proxy"))
                }
                FieldSource::Ephemeral => continue,
            };
            self.field(spec.field)
                .update(cx, |s, cx| s.set_value(val, window, cx));
        }
        let http_bypass = first_non_empty(http.bypass, self.cfg_input_str("no-proxy"));
        self.no_proxy_input
            .update(cx, |s, cx| s.set_value(http_bypass, window, cx));
        let p2p_bypass = first_non_empty(p2p.bypass, self.cfg_input_str("p2p-no-proxy"));
        self.p2p_no_proxy_input
            .update(cx, |s, cx| s.set_value(p2p_bypass, window, cx));
        let trackers = self.cfg_input_str("bt-tracker").replace(',', "\n");
        self.bt_tracker_input
            .update(cx, |s, cx| s.set_value(trackers, window, cx));
        let ua = self.cfg_input_str("user-agent");
        self.ua_input
            .update(cx, |s, cx| s.set_value(ua, window, cx));
        self.rpc_host = Self::rpc_host_select(&self.config, &self.core.i18n(), window, cx);
    }

    fn load_async_metadata(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        spawn_core(
            &self.core,
            |core| async move {
                let autostart = tokio::task::spawn_blocking(os_services::is_autostart_enabled)
                    .await
                    .unwrap_or(false);
                let protocols =
                    tokio::task::spawn_blocking(protocol_handlers::query_default_clients)
                        .await
                        .unwrap_or(DefaultProtocolClients {
                            supported: false,
                            groups: BTreeMap::new(),
                        });
                let browsers = core
                    .list_browsers()
                    .await
                    .into_iter()
                    .filter(|b| b.available)
                    .map(|b| CookieBrowser {
                        id: b.id,
                        name: b.name,
                    })
                    .collect();
                let sinks = core.list_upload_sinks().await;
                let default_sink = core.get_default_upload_sink().await;
                let rules = core.list_upload_rules().await;
                let jobs_len = core.list_upload_jobs().await.as_array().map_or(0, Vec::len);
                (
                    autostart,
                    protocols,
                    browsers,
                    sinks,
                    default_sink,
                    rules,
                    jobs_len,
                )
            },
            window,
            cx,
            |v, res, _, cx| {
                if let Ok((auto, protos, browsers, sinks, def_sink, rules, jobs)) = res {
                    v.autostart_enabled = auto;
                    v.protocols = protos;
                    v.cookie_browsers = browsers;
                    v.upload_sinks = sinks;
                    v.default_sink_id = def_sink;
                    v.upload_rules = rules;
                    v.upload_jobs_count = jobs;
                    cx.notify();
                }
            },
        );
    }

    fn proxy_text_snapshot(&self, cx: &App) -> ProxyTextSnapshot {
        ProxyTextSnapshot {
            http_server: self.field_val(PrefField::Proxy, cx).trim().to_string(),
            http_bypass: self.no_proxy_input.read(cx).value().trim().to_string(),
            p2p_server: self.field_val(PrefField::P2pProxy, cx).trim().to_string(),
            p2p_bypass: self.p2p_no_proxy_input.read(cx).value().trim().to_string(),
        }
    }

    fn pref_save_tx(&self, cx: &mut App) -> tokio::sync::mpsc::UnboundedSender<QueuedPatchRequest> {
        if let Some(worker) = cx.try_global::<PrefSaveWorker>() {
            if !worker.tx.is_closed() {
                return worker.tx.clone();
            }
        }
        let tx = spawn_pref_save_worker(self.core.clone());
        cx.set_global(PrefSaveWorker { tx: tx.clone() });
        tx
    }

    pub fn save_patch(&mut self, patch: Value, window: &mut Window, cx: &mut Context<Self>) {
        self.save_pending_patch(PendingPatch::Raw(patch), window, cx);
    }

    fn save_proxy_change(
        &mut self,
        change: ProxyChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.proxy_text_snapshot(cx);
        self.save_pending_patch(PendingPatch::Proxy { change, text }, window, cx);
    }

    fn save_pending_patch(
        &mut self,
        item: PendingPatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shell_bus = cx.try_global::<ShellBus>().cloned();
        let tx = self.pref_save_tx(cx);
        let (reply_tx, reply_rx) = futures_channel::oneshot::channel();
        if tx
            .send(QueuedPatchRequest {
                item,
                shell_bus: shell_bus.clone(),
                reply: reply_tx,
            })
            .is_err()
        {
            toast::error("Preference save queue unavailable", window, cx);
            return;
        }
        self.in_flight_saves += 1;
        if self.busy == PrefBusy::Idle {
            self.busy = PrefBusy::Saving;
            cx.notify();
        }
        cx.spawn_in(window, async move |this, cx| {
            let Ok(outcome) = reply_rx.await else {
                let _ = this.update_in(cx, |v, _, cx| {
                    v.in_flight_saves = v.in_flight_saves.saturating_sub(1);
                    if v.in_flight_saves == 0 && v.busy == PrefBusy::Saving {
                        v.busy = PrefBusy::Idle;
                    }
                    cx.notify();
                });
                return;
            };
            let relaunch_now = outcome.relaunch_now;
            let updated = this.update_in(cx, |v, w, cx| {
                v.finish_save_patch(outcome, w, cx);
                cx.notify();
            });
            if updated.is_err() && relaunch_now {
                if let Some(bus) = shell_bus {
                    bus.send(ShellCommand::RestartApp);
                }
            }
        })
        .detach();
    }

    fn finish_save_patch(
        &mut self,
        outcome: PatchSaveOutcome,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.in_flight_saves = self.in_flight_saves.saturating_sub(1);
        if self.in_flight_saves == 0 && self.busy == PrefBusy::Saving {
            self.busy = PrefBusy::Idle;
        }
        let t = self.core.i18n();
        match outcome.result {
            Ok(effect) => {
                if let Ok(fresh) = self.core.get_config() {
                    self.config = fresh;
                }
                if outcome
                    .patch
                    .as_object()
                    .is_some_and(|m| m.contains_key("rpc-host") || m.contains_key("locale"))
                {
                    let t = self.core.i18n();
                    self.rpc_host = Self::rpc_host_select(&self.config, &t, w, cx);
                }
                apply_risuko_theme(&self.config, w.appearance(), cx);
                (self.on_config_changed)(w, cx);
                match effect {
                    PreferenceApplyEffect::AppRestartRequired => {}
                    PreferenceApplyEffect::EngineRestarted => {
                        toast::success(t.t("app.mobile.engine-restarted"), w, cx);
                    }
                    PreferenceApplyEffect::Live => {
                        toast::success(t.t("preferences.save-success-message"), w, cx);
                    }
                }
            }
            Err(e) => toast::error(e, w, cx),
        }
        if outcome.relaunch_now {
            toast::info(t.t("app.update-relaunching"), w, cx);
            if let Some(bus) = cx.try_global::<ShellBus>() {
                bus.send(ShellCommand::RestartApp);
            }
        }
    }

    fn save_form_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy != PrefBusy::Idle || self.in_flight_saves > 0 {
            return;
        }
        let mut map = Map::new();
        for spec in FIELD_SPECS {
            if !spec.save_in_footer {
                continue;
            }
            if let FieldSource::Key(key) = spec.source {
                let val = self.field_val(spec.field, cx);
                if val != self.cfg_input_str(key) {
                    map.insert(key.to_string(), Value::String(val));
                }
            }
        }
        let trackers =
            risuko_bt::torrent::split_tracker_list(&self.bt_tracker_input.read(cx).value())
                .collect::<Vec<_>>()
                .join(",");
        if trackers != self.cfg_input_str("bt-tracker") {
            map.insert("bt-tracker".to_string(), Value::String(trackers));
        }
        let ua = header_value(&self.ua_input.read(cx).value());
        if ua != self.cfg_input_str("user-agent") {
            map.insert("user-agent".to_string(), Value::String(ua));
        }
        if let Some(host) = self.rpc_host.read(cx).selected_value() {
            if *host != self.cfg_str("rpc-host", "127.0.0.1") {
                map.insert("rpc-host".to_string(), Value::String(host.clone()));
            }
        }
        let next_proxy = risuko_engine::config::normalize_proxy_config(
            &self.build_updated_proxy(None, None, None, cx),
        );
        if next_proxy != self.normalized_proxy() {
            map.insert("proxy".to_string(), next_proxy);
        }
        if map.is_empty() {
            toast::info(
                self.core.i18n().t("preferences.save-success-message"),
                window,
                cx,
            );
            return;
        }
        self.save_patch(Value::Object(map), window, cx);
    }

    fn input_box(
        &self,
        field: PrefField,
        label_key: &str,
        t: &I18n,
        palette: RisukoPalette,
    ) -> Div {
        let label = t.t(label_key);
        field_box(
            label.clone(),
            div()
                .id(SharedString::from(format!("pref-field-{field:?}")))
                .child(control_input(self.field(field), palette).aria_label(label))
                .test_support(),
            palette,
        )
    }

    fn input_pair(
        &self,
        a: (PrefField, &str),
        b: (PrefField, &str),
        t: &I18n,
        palette: RisukoPalette,
    ) -> Div {
        h_flex()
            .gap(px(10.))
            .child(div().flex_1().child(self.input_box(a.0, a.1, t, palette)))
            .child(div().flex_1().child(self.input_box(b.0, b.1, t, palette)))
    }

    fn toggle_row(
        &self,
        spec: &ToggleSpec,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let key = spec.key;
        let checked = self.cfg_bool(key, spec.default);
        switch_row(
            spec.id,
            t.t(spec.label_key),
            spec.desc_key.map(|k| t.t(k)),
            checked,
            palette,
            cx.listener(move |this, val: &bool, w, cx| {
                this.save_patch(json!({ key: *val }), w, cx);
            }),
        )
    }

    fn port_dice_row(
        &self,
        label: String,
        field: PrefField,
        dice_id: &'static str,
        secret: bool,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let input = control_input(self.field(field), palette).aria_label(label.clone());
        let input = if secret {
            input.content_type(InputContentType::Password).mask_toggle()
        } else {
            input
        };
        field_box(
            label,
            h_flex()
                .gap(px(6.))
                .child(div().flex_1().min_w_0().child(input))
                .child(
                    IconBtn::new(dice_id, IconName::Dices)
                        .size_px(30., 14.)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            let val = if secret {
                                risuko_engine::config::generate_rpc_secret()
                            } else {
                                random_port()
                            };
                            this.field(field)
                                .update(cx, |s, cx| s.set_value(val, w, cx));
                            cx.notify();
                        }))
                        .render(palette),
                ),
            palette,
        )
    }

    fn render_startup_card(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        section_card(
            IconName::Power,
            t.t("preferences.startup"),
            v_flex()
                .gap(px(10.))
                .child(switch_row(
                    "sw-autostart",
                    t.t("preferences.open-at-login"),
                    None,
                    self.autostart_enabled,
                    palette,
                    cx.listener(|this, val: &bool, w, cx| {
                        let target = *val;
                        spawn_core_result(
                            &this.core,
                            move |_| async move {
                                tokio::task::spawn_blocking(move || {
                                    os_services::set_autostart(target)
                                })
                                .await
                                .map_err(|e| e.to_string())?
                            },
                            w,
                            cx,
                            move |v, res, w, cx| match res {
                                Ok(()) => {
                                    v.autostart_enabled = target;
                                    v.save_patch(json!({ "open-at-login": target }), w, cx);
                                }
                                Err(e) => toast::error(e, w, cx),
                            },
                        );
                    }),
                ))
                .child(self.toggle_row(
                    &toggle(
                        "sw-resume-launch",
                        "resume-all-when-app-launched",
                        "preferences.auto-resume-all",
                        None,
                        false,
                    ),
                    t,
                    palette,
                    cx,
                ))
                .child(self.toggle_row(
                    &toggle(
                        "sw-purge-start",
                        "purge-record-on-start",
                        "preferences.purge-record-on-start",
                        None,
                        false,
                    ),
                    t,
                    palette,
                    cx,
                )),
            palette,
        )
    }

    fn render_basic_startup_dir(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> (Div, Div) {
        let dir_sec = section_card(
            IconName::Folder,
            t.t("preferences.default-dir"),
            v_flex()
                .gap(px(10.))
                .child(
                    h_flex()
                        .gap(px(6.))
                        .child(
                            div().flex_1().min_w_0().child(
                                control_input(self.field(PrefField::Dir), palette)
                                    .readonly(true)
                                    .aria_label(t.t("preferences.default-dir")),
                            ),
                        )
                        .child(
                            UiBtn::new("pref-pick-dir", t.t("app.browse"))
                                .on_click(cx.listener(|_, _, w, cx| {
                                    let rx = prompt_directory(cx);
                                    cx.spawn_in(w, async move |this, cx| {
                                        if let Ok(Ok(Some(paths))) = rx.await {
                                            if let Some(p) = paths.into_iter().next() {
                                                let s = p.to_string_lossy().into_owned();
                                                let _ = this.update_in(cx, |v, w, cx| {
                                                    v.field(PrefField::Dir).update(cx, |st, cx| {
                                                        st.set_value(s.clone(), w, cx)
                                                    });
                                                    v.save_patch(json!({ "dir": s }), w, cx);
                                                });
                                            }
                                        }
                                    })
                                    .detach();
                                }))
                                .render(palette, cx),
                        ),
                )
                .child(self.toggle_row(
                    &toggle(
                        "sw-auto-rename",
                        "auto-file-renaming",
                        "preferences.auto-file-renaming",
                        Some("preferences.auto-file-renaming-tips"),
                        true,
                    ),
                    t,
                    palette,
                    cx,
                ))
                .child(self.toggle_row(
                    &toggle(
                        "sw-remote-time",
                        "use-remote-file-time",
                        "preferences.use-remote-file-time",
                        Some("preferences.use-remote-file-time-tips"),
                        false,
                    ),
                    t,
                    palette,
                    cx,
                )),
            palette,
        );
        (self.render_startup_card(t, palette, cx), dir_sec)
    }

    fn render_basic(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let speed_on = self
            .config
            .as_object()
            .map(EngineMode::from_config)
            .unwrap_or(EngineMode::Max)
            == EngineMode::Limit;
        let (startup, dir_sec) = self.render_basic_startup_dir(t, palette, cx);

        let transfer = section_card(
            IconName::SlidersHorizontal,
            t.t("preferences.transfer-settings"),
            v_flex()
                .gap(px(10.))
                .child(switch_row(
                    "sw-speed-limit",
                    t.t("preferences.speed-limit-enabled"),
                    Some(t.t("preferences.speed-limit-enabled-description")),
                    speed_on,
                    palette,
                    cx.listener(|this, val: &bool, w, cx| {
                        let mode = if *val { "limit" } else { "max" };
                        this.save_patch(json!({ "engine-mode": mode }), w, cx);
                    }),
                ))
                .child(self.input_pair(
                    (PrefField::DlLimit, "preferences.transfer-speed-download"),
                    (PrefField::UlLimit, "preferences.transfer-speed-upload"),
                    t,
                    palette,
                ))
                .child(self.input_pair(
                    (
                        PrefField::MaxConcurrent,
                        "preferences.max-concurrent-downloads",
                    ),
                    (PrefField::Split, "preferences.connections-per-task"),
                    t,
                    palette,
                )),
            palette,
        );

        let mut bt_col = v_flex().gap(px(10.));
        for spec in BT_TOGGLES {
            bt_col = bt_col.child(self.toggle_row(spec, t, palette, cx));
        }
        bt_col = bt_col.child(
            h_flex()
                .gap(px(10.))
                .child(
                    div().flex_1().child(field_box(
                        t.t("preferences.seed-ratio"),
                        control_input(self.field(PrefField::SeedRatio), palette)
                            .aria_label(t.t("preferences.seed-ratio")),
                        palette,
                    )),
                )
                .child(
                    div().flex_1().child(field_box(
                        format!(
                            "{} ({})",
                            t.t("preferences.seed-time"),
                            t.t("preferences.seed-time-unit")
                        ),
                        control_input(self.field(PrefField::SeedTime), palette)
                            .aria_label(t.t("preferences.seed-time")),
                        palette,
                    )),
                ),
        );
        let bt_sec = section_card(
            IconName::Magnet,
            t.t("preferences.bt-settings"),
            bt_col,
            palette,
        );

        let mut mgmt_col = v_flex().gap(px(10.));
        for spec in TASK_MGMT_TOGGLES {
            mgmt_col = mgmt_col.child(self.toggle_row(spec, t, palette, cx));
        }
        let mgmt_sec = section_card(
            IconName::ListChecks,
            t.t("preferences.task-manage"),
            mgmt_col,
            palette,
        );

        v_flex()
            .gap(px(14.))
            .child(startup)
            .child(dir_sec)
            .child(transfer)
            .child(bt_sec)
            .child(mgmt_sec)
    }

    fn seg_str_pref(
        &self,
        id_prefix: &'static str,
        cfg_key: &'static str,
        cur: &str,
        opts: &[(&'static str, &'static str)],
        t: &I18n,
        cx: &mut Context<Self>,
    ) -> (usize, Vec<SegTabItem>) {
        let idx = opts.iter().position(|(v, _)| *v == cur).unwrap_or(0);
        let tabs = opts
            .iter()
            .map(|&(val, key)| {
                SegTabItem::new(
                    SharedString::from(format!("{id_prefix}-{val}")),
                    t.t(key),
                    cx.listener(move |this, _, w, cx| {
                        this.save_patch(json!({ cfg_key: val }), w, cx);
                    }),
                )
            })
            .collect();
        (idx, tabs)
    }

    fn render_theme_and_langs(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> (Div, Div) {
        let theme_val = self.cfg_str("theme", "auto");
        let cur_locale = self.cfg_str("locale", "auto");
        let mut theme_row = h_flex().gap(px(10.));
        for (val, key, preview_bg, accent) in [
            (
                "auto",
                "preferences.theme-auto",
                rgb(0x3a3d46),
                rgb(0x619eff),
            ),
            (
                "light",
                "preferences.theme-light",
                rgb(0xf8f8f9),
                rgb(0x619eff),
            ),
            (
                "dark",
                "preferences.theme-dark",
                rgb(0x161616),
                rgb(0x619eff),
            ),
        ] {
            let active = theme_val == val;
            theme_row = theme_row.child(
                v_flex()
                    .id(SharedString::from(format!("theme-card-{val}")))
                    .flex_1()
                    .p(px(10.))
                    .gap(px(8.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .border_1()
                    .bg(if active {
                        palette.primary_soft
                    } else {
                        palette.surface_1
                    })
                    .border_color(if active {
                        palette.primary
                    } else {
                        palette.border
                    })
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.save_patch(json!({ "theme": val }), w, cx);
                    }))
                    .child(
                        div()
                            .h(px(36.))
                            .rounded(px(5.))
                            .bg(preview_bg)
                            .p(px(6.))
                            .child(div().w(px(28.)).h(px(6.)).rounded(px(3.)).bg(accent)),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_medium()
                            .text_color(palette.text_1)
                            .child(t.t(key)),
                    )
                    .test_support(),
            );
        }

        let mut langs = h_flex().flex_wrap().gap(px(6.));
        for loc in AVAILABLE_LOCALES {
            let tag = loc.tag;
            langs = langs.child(chip_btn(
                SharedString::from(format!("lang-{tag}")),
                loc.native_label,
                cur_locale == tag,
                true,
                palette,
                cx.listener(move |this, _, w, cx| {
                    this.save_patch(json!({ "locale": tag }), w, cx);
                }),
            ));
        }
        (theme_row, langs)
    }

    fn render_typography_card(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let cur_font = self.cfg_str("font-family", "system");
        let cur_size = self.cfg_str("font-size", "default");
        let (font_idx, font_tabs) = self.seg_str_pref(
            "font",
            "font-family",
            &cur_font,
            &[
                ("system", "preferences.font-family-system"),
                ("rounded", "preferences.font-family-rounded"),
                ("serif", "preferences.font-family-serif"),
                ("mono", "preferences.font-family-mono"),
            ],
            t,
            cx,
        );
        let (size_idx, size_tabs) = self.seg_str_pref(
            "fsize",
            "font-size",
            &cur_size,
            &[
                ("small", "preferences.font-size-small-short"),
                ("default", "preferences.font-size-default-short"),
                ("large", "preferences.font-size-large-short"),
                ("extra-large", "preferences.font-size-extra-large-short"),
            ],
            t,
            cx,
        );
        section_card(
            IconName::FileText,
            t.t("preferences.appearance-typography"),
            v_flex()
                .gap(px(10.))
                .child(field_box(
                    t.t("preferences.font-family"),
                    segmented_tabs(
                        "pref-font-pill",
                        font_idx,
                        font_tabs,
                        t.is_rtl(),
                        palette,
                        window,
                        cx,
                    ),
                    palette,
                ))
                .child(field_box(
                    t.t("preferences.font-size"),
                    segmented_tabs(
                        "pref-size-pill",
                        size_idx,
                        size_tabs,
                        t.is_rtl(),
                        palette,
                        window,
                        cx,
                    ),
                    palette,
                ))
                .child(
                    div()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(6.))
                        .bg(palette.surface_2)
                        .font_family(font_family_for_pref(&cur_font))
                        .text_size(px(font_size_for_pref(&cur_size)))
                        .text_color(palette.text_1)
                        .child(t.t("preferences.font-family-sample")),
                ),
            palette,
        )
    }

    fn render_window_card(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let cur_style = self.cfg_str("task-list-style", "compact");
        let run_mode = self.cfg_i64("run-mode", 1);
        let (style_idx, style_tabs) = self.seg_str_pref(
            "list-style",
            "task-list-style",
            &cur_style,
            &[
                ("compact", "preferences.task-list-style-compact"),
                ("card", "preferences.task-list-style-card"),
            ],
            t,
            cx,
        );
        let run_tabs = vec![
            SegTabItem::new(
                "run-mode-standard",
                t.t("preferences.run-mode-standard"),
                cx.listener(|this, _, w, cx| {
                    this.save_patch(json!({ "run-mode": 1 }), w, cx);
                }),
            ),
            SegTabItem::new(
                "run-mode-tray",
                t.t("preferences.run-mode-tray"),
                cx.listener(|this, _, w, cx| {
                    this.save_patch(json!({ "run-mode": 2 }), w, cx);
                }),
            ),
        ];
        let body = v_flex()
            .gap(px(10.))
            .child(field_box(
                t.t("preferences.task-list-style"),
                segmented_tabs(
                    "pref-style-pill",
                    style_idx,
                    style_tabs,
                    t.is_rtl(),
                    palette,
                    window,
                    cx,
                ),
                palette,
            ))
            .child(self.toggle_row(
                &toggle(
                    "sw-sidebar-collapsed",
                    "sidebar-collapsed",
                    "preferences.sidebar-collapsed",
                    Some("preferences.sidebar-collapsed-description"),
                    false,
                ),
                t,
                palette,
                cx,
            ))
            .child(field_box(
                t.t("preferences.run-mode"),
                segmented_tabs(
                    "pref-run-pill",
                    usize::from(run_mode != 1),
                    run_tabs,
                    t.is_rtl(),
                    palette,
                    window,
                    cx,
                ),
                palette,
            ))
            .child(self.toggle_row(
                &toggle(
                    "sw-tray-speed",
                    "tray-speedometer",
                    "preferences.tray-speedometer",
                    None,
                    false,
                ),
                t,
                palette,
                cx,
            ));
        #[cfg(not(target_os = "macos"))]
        let body = body.child(self.toggle_row(
            &toggle(
                "sw-hide-app-menu",
                "hide-app-menu",
                "preferences.hide-app-menu",
                None,
                false,
            ),
            t,
            palette,
            cx,
        ));
        section_card(
            IconName::LayoutGrid,
            t.t("preferences.appearance-window"),
            body,
            palette,
        )
    }

    fn render_appearance(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let (theme_row, langs) = self.render_theme_and_langs(t, palette, cx);
        v_flex()
            .gap(px(14.))
            .child(section_card(
                IconName::Palette,
                t.t("preferences.appearance-theme"),
                theme_row,
                palette,
            ))
            .child(section_card(
                IconName::Network,
                t.t("preferences.language"),
                langs,
                palette,
            ))
            .child(self.render_typography_card(t, palette, window, cx))
            .child(self.render_window_card(t, palette, window, cx))
    }

    fn render_proxy_card(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let proxy = self.normalized_proxy();
        let http_on = proxy
            .pointer("/http/enable")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let p2p_on = proxy
            .pointer("/p2p/enable")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let scopes: BTreeSet<String> = proxy
            .pointer("/http/scope")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();

        let mut scope_row = h_flex().flex_wrap().gap(px(12.));
        for (sid, key) in [
            ("download", "preferences.proxy-scope-download"),
            ("update-app", "preferences.proxy-scope-update-app"),
            ("update-trackers", "preferences.proxy-scope-update-trackers"),
        ] {
            scope_row = scope_row.child(
                Checkbox::new(SharedString::from(format!("proxy-scope-{sid}")))
                    .checked(scopes.contains(sid))
                    .label(t.t(key))
                    .on_click(cx.listener(move |this, val: &bool, w, cx| {
                        this.save_proxy_change(
                            ProxyChange::HttpScope {
                                id: sid,
                                enabled: *val,
                            },
                            w,
                            cx,
                        );
                    })),
            );
        }
        section_card(
            IconName::Network,
            t.t("preferences.proxy"),
            v_flex()
                .gap(px(10.))
                .child(switch_row(
                    "sw-enable-proxy",
                    t.t("preferences.enable-proxy"),
                    None,
                    http_on,
                    palette,
                    cx.listener(|this, v: &bool, w, cx| {
                        this.save_proxy_change(ProxyChange::HttpEnable(*v), w, cx);
                    }),
                ))
                .child(
                    h_flex()
                        .items_start()
                        .gap(px(10.))
                        .child(div().flex_1().child(self.input_box(
                            PrefField::Proxy,
                            "preferences.proxy-http-profile",
                            t,
                            palette,
                        )))
                        .child(div().flex_1().child(textarea_box(
                            t.t("preferences.proxy-bypass-input-tips"),
                            &self.no_proxy_input,
                            palette,
                        ))),
                )
                .child(scope_row)
                .child(switch_row(
                    "sw-enable-p2p-proxy",
                    t.t("preferences.enable-p2p-proxy"),
                    None,
                    p2p_on,
                    palette,
                    cx.listener(|this, v: &bool, w, cx| {
                        this.save_proxy_change(ProxyChange::P2pEnable(*v), w, cx);
                    }),
                ))
                .child(
                    h_flex()
                        .items_start()
                        .gap(px(10.))
                        .child(div().flex_1().child(self.input_box(
                            PrefField::P2pProxy,
                            "preferences.proxy-p2p-profile",
                            t,
                            palette,
                        )))
                        .child(div().flex_1().child(textarea_box(
                            t.t("preferences.proxy-p2p-tcp-bypass"),
                            &self.p2p_no_proxy_input,
                            palette,
                        ))),
                ),
            palette,
        )
    }

    fn render_advanced_network(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let doh_prov = self.cfg_str("doh-provider", "cloudflare");
        let mut doh_chips = h_flex().flex_wrap().gap(px(6.));
        for &(val, url, boot) in DOH_PROVIDERS {
            let label = t.t(&format!("preferences.doh-provider-{val}"));
            doh_chips = doh_chips.child(chip_btn(
                SharedString::from(format!("doh-{val}")),
                label,
                doh_prov == val,
                false,
                palette,
                cx.listener(move |this, _, w, cx| {
                    let next_url = if val == "custom" {
                        this.field_val(PrefField::DohUrl, cx)
                    } else {
                        this.field(PrefField::DohUrl)
                            .update(cx, |s, cx| s.set_value(url.to_string(), w, cx));
                        url.to_string()
                    };
                    this.save_patch(
                        json!({ "doh-provider": val, "doh-url": next_url, "doh-bootstrap": boot }),
                        w,
                        cx,
                    );
                }),
            ));
        }

        let syncing = self.busy == PrefBusy::SyncTrackers;
        v_flex()
            .gap(px(14.))
            .child(self.render_proxy_card(t, palette, cx))
            .child(section_card(
                IconName::Radar,
                t.t("preferences.doh"),
                v_flex()
                    .gap(px(10.))
                    .child(self.toggle_row(
                        &ToggleSpec {
                            id: "sw-doh-enable",
                            key: "doh-enable",
                            label_key: "preferences.doh-enable",
                            desc_key: Some("preferences.doh-tips"),
                            default: false,
                        },
                        t,
                        palette,
                        cx,
                    ))
                    .child(self.toggle_row(
                        &ToggleSpec {
                            id: "sw-doh-fallback",
                            key: "doh-fallback",
                            label_key: "preferences.doh-fallback",
                            desc_key: Some("preferences.doh-fallback-tips"),
                            default: true,
                        },
                        t,
                        palette,
                        cx,
                    ))
                    .child(doh_chips)
                    .child(field_box(
                        t.t("preferences.doh-url"),
                        control_input(self.field(PrefField::DohUrl), palette)
                            .aria_label(t.t("preferences.doh-url")),
                        palette,
                    )),
                palette,
            ))
            .child(section_card(
                IconName::Radio,
                t.t("preferences.bt-tracker"),
                v_flex()
                    .gap(px(10.))
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(self.toggle_row(
                                &ToggleSpec {
                                    id: "sw-auto-sync-tr",
                                    key: "auto-sync-tracker",
                                    label_key: "preferences.auto-sync-tracker",
                                    desc_key: None,
                                    default: true,
                                },
                                t,
                                palette,
                                cx,
                            ))
                            .child(
                                UiBtn::new(
                                    "pref-sync-trackers",
                                    t.t("preferences.sync-tracker-tips"),
                                )
                                .icon(IconName::RefreshCw)
                                .loading(syncing)
                                .disabled(self.busy != PrefBusy::Idle && !syncing)
                                .on_click(cx.listener(|this, _, w, cx| this.sync_trackers(w, cx)))
                                .render(palette, cx),
                            ),
                    )
                    .child(
                        control_textarea(&self.bt_tracker_input, palette)
                            .aria_label(t.t("preferences.bt-tracker")),
                    ),
                palette,
            ))
    }

    fn sync_trackers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy != PrefBusy::Idle {
            return;
        }
        let sources: Vec<String> = self
            .config
            .get("tracker-source")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .filter(|v: &Vec<String>| !v.is_empty())
            .unwrap_or_else(|| {
                TRACKER_SOURCE_OPTIONS
                    .iter()
                    .take(2)
                    .map(|o| o.url.to_string())
                    .collect()
            });
        self.busy = PrefBusy::SyncTrackers;
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move { c.sync_trackers(sources).await },
            window,
            cx,
            |v, res, w, cx| {
                v.busy = PrefBusy::Idle;
                match res {
                    Ok(merged) => {
                        if let Ok(fresh) = v.core.get_config() {
                            v.config = fresh;
                        }
                        v.bt_tracker_input
                            .update(cx, |s, cx| s.set_value(merged.replace(',', "\n"), w, cx));
                        toast::success(v.core.i18n().t("preferences.save-success-message"), w, cx);
                    }
                    Err(e) => toast::error(e, w, cx),
                }
                cx.notify();
            },
        );
    }

    fn import_cookies_from_browser(
        &mut self,
        bid: String,
        bname: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy != PrefBusy::Idle {
            return;
        }
        let raw = self.field_val(PrefField::CookieUrl, cx).trim().to_string();
        if raw.is_empty() {
            toast::warning(
                self.core.i18n().t("task.new-task-uris-required"),
                window,
                cx,
            );
            return;
        }
        let url = if raw.contains("://") {
            raw
        } else {
            format!("https://{raw}")
        };
        self.busy = PrefBusy::ImportCookie(bid.clone());
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move { c.import_browser_cookies(&bid, &url, true, None).await },
            window,
            cx,
            move |v, res, w, cx| {
                v.busy = PrefBusy::Idle;
                let t = v.core.i18n();
                match res {
                    Ok(imp) => toast::success(
                        t.t_args(
                            "task.task-cookie-import-success",
                            &[("count", &imp.count.to_string()), ("browser", &bname)],
                        ),
                        w,
                        cx,
                    ),
                    Err(e) => toast::error(e, w, cx),
                }
                cx.notify();
            },
        );
    }

    fn render_protocols_and_cookies(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> (Div, Div) {
        let mut proto_col = v_flex().gap(px(8.));
        for (grp, enabled) in &self.protocols.groups {
            let g = grp.clone();
            proto_col = proto_col.child(switch_row(
                SharedString::from(format!("proto-{grp}")),
                grp.to_uppercase(),
                None,
                *enabled,
                palette,
                cx.listener(move |this, val: &bool, w, cx| {
                    let group = g.clone();
                    let next = *val;
                    spawn_core_result(
                        &this.core,
                        move |_| async move {
                            tokio::task::spawn_blocking(move || {
                                protocol_handlers::set_default_client(&group, next)
                            })
                            .await
                            .map_err(|e| e.to_string())?
                        },
                        w,
                        cx,
                        move |v, res, w, cx| match res {
                            Ok(next_protocols) => {
                                v.protocols = next_protocols;
                                toast::success(
                                    v.core.i18n().t("preferences.save-success-message"),
                                    w,
                                    cx,
                                );
                                cx.notify();
                            }
                            Err(e) => toast::error(e, w, cx),
                        },
                    );
                }),
            ));
        }

        let mut cookie_btns = h_flex().flex_wrap().gap(px(6.));
        if self.cookie_browsers.is_empty() {
            cookie_btns = cookie_btns.child(
                div()
                    .text_size(px(12.))
                    .text_color(palette.text_3)
                    .child(t.t("task.task-cookie-import-no-browsers")),
            );
        } else {
            for b in &self.cookie_browsers {
                let bid = b.id.clone();
                let bname = b.name.clone();
                let loading = self.busy == PrefBusy::ImportCookie(bid.clone());
                let other_busy = self.busy != PrefBusy::Idle && !loading;
                cookie_btns = cookie_btns.child(
                    UiBtn::new(
                        SharedString::from(format!("imp-cookie-{bid}")),
                        bname.clone(),
                    )
                    .size(BtnSize::Xs)
                    .loading(loading)
                    .disabled(other_busy)
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.import_cookies_from_browser(bid.clone(), bname.clone(), w, cx);
                    }))
                    .render(palette, cx),
                );
            }
        }
        (proto_col, cookie_btns)
    }

    fn render_confirm_reset_bar(
        &self,
        act: PrefConfirmAction,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let msg_key = match act {
            PrefConfirmAction::ResetSession => "preferences.session-reset-confirm",
            PrefConfirmAction::FactoryReset => "preferences.factory-reset-confirm",
        };
        let loading = self.busy == PrefBusy::Reset(act);
        h_flex()
            .p(px(10.))
            .rounded(px(6.))
            .bg(palette.surface_2)
            .border_1()
            .border_color(palette.danger)
            .justify_between()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .text_size(px(12.))
                    .text_color(palette.text_1)
                    .child(t.t(msg_key)),
            )
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(
                        UiBtn::new("pref-confirm-cancel", t.t("app.cancel"))
                            .size(BtnSize::Xs)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirm_action = None;
                                cx.notify();
                            }))
                            .render(palette, cx),
                    )
                    .child(
                        UiBtn::new("pref-confirm-yes", t.t("app.yes"))
                            .danger()
                            .size(BtnSize::Xs)
                            .loading(loading)
                            .disabled(self.busy != PrefBusy::Idle && !loading)
                            .on_click(cx.listener(move |this, _, w, cx| this.run_reset(act, w, cx)))
                            .render(palette, cx),
                    ),
            )
    }

    fn render_log_level_row(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let cur = self.cfg_str("log-level", "info").to_ascii_lowercase();
        let mut row = h_flex().flex_wrap().gap(px(6.));
        for (lvl, key) in [
            ("error", "health.log-levels.error"),
            ("warn", "health.log-levels.warn"),
            ("info", "health.log-levels.info"),
            ("debug", "health.log-levels.debug"),
            ("trace", "health.log-levels.trace"),
        ] {
            row = row.child(chip_btn(
                SharedString::from(format!("pref-log-level-{lvl}")),
                t.t(key),
                cur == lvl,
                true,
                palette,
                cx.listener(move |this, _, w, cx| {
                    this.save_patch(json!({ "log-level": lvl }), w, cx);
                }),
            ));
        }
        field_box(t.t("app.mobile.log-level"), row, palette)
    }

    fn render_developer_card(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let confirm_bar = self
            .confirm_action
            .map(|act| self.render_confirm_reset_bar(act, t, palette, cx));
        let log_dir = self.core.log_dir.to_string_lossy().into_owned();
        section_card(
            IconName::Wrench,
            t.t("preferences.developer"),
            v_flex()
                .gap(px(10.))
                .child(field_box(
                    t.t("preferences.user-agent"),
                    div()
                        .id("pref-field-UserAgent")
                        .child(
                            control_textarea(&self.ua_input, palette)
                                .text_size(px(14.))
                                .aria_label(t.t("preferences.user-agent")),
                        )
                        .test_support(),
                    palette,
                ))
                .child(self.render_log_level_row(t, palette, cx))
                .child(self.toggle_row(
                    &toggle(
                        "sw-no-netrc",
                        "no-netrc",
                        "preferences.no-netrc",
                        Some("preferences.no-netrc-tips"),
                        false,
                    ),
                    t,
                    palette,
                    cx,
                ))
                .child(self.toggle_row(
                    &toggle(
                        "sw-script-enable",
                        "completion-script-enabled",
                        "preferences.completion-script-enabled",
                        Some("preferences.completion-script-tips"),
                        false,
                    ),
                    t,
                    palette,
                    cx,
                ))
                .child(self.input_pair(
                    (
                        PrefField::ScriptCmd,
                        "preferences.completion-script-command",
                    ),
                    (PrefField::ScriptArgs, "preferences.completion-script-args"),
                    t,
                    palette,
                ))
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(palette.text_3)
                                .child(format!("{}: {log_dir}", t.t("preferences.app-log-path"))),
                        )
                        .child(
                            UiBtn::new("pref-reveal-logs", t.t("health.fixes.open-log-dir"))
                                .size(BtnSize::Xs)
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    toast::reveal_folder(&log_dir, &this.core.i18n(), w, cx);
                                }))
                                .render(palette, cx),
                        ),
                )
                .child(
                    h_flex()
                        .gap(px(8.))
                        .child(
                            UiBtn::new("pref-reset-session", t.t("preferences.session-reset"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_action = Some(PrefConfirmAction::ResetSession);
                                    cx.notify();
                                }))
                                .render(palette, cx),
                        )
                        .child(
                            UiBtn::new("pref-factory-reset", t.t("preferences.factory-reset"))
                                .danger()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_action = Some(PrefConfirmAction::FactoryReset);
                                    cx.notify();
                                }))
                                .render(palette, cx),
                        ),
                )
                .when_some(confirm_bar, |c, bar| c.child(bar)),
            palette,
        )
    }

    fn render_rpc_host_field(&self, t: &I18n, palette: RisukoPalette, cx: &Context<Self>) -> Div {
        let rpc_exposed = self
            .rpc_host
            .read(cx)
            .selected_value()
            .is_some_and(|h| !risuko_engine::engine::rpc::is_loopback_host(h));
        v_flex()
            .gap(px(4.))
            .child(field_label(t.t("preferences.rpc-host"), palette))
            .child(
                Select::new(&self.rpc_host)
                    .disabled(self.busy == PrefBusy::Saving)
                    .accessibility_label(t.t("preferences.rpc-host")),
            )
            .when(rpc_exposed, |col| {
                col.child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette.warning)
                        .child(t.t("preferences.rpc-host-exposed-tips")),
                )
            })
    }

    fn render_rpc_card(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let rpc_url_btn = UiBtn::new("copy-rpc-url", t.t("preferences.copy-rpc-url"))
            .size(BtnSize::Xs)
            .icon(IconName::Copy)
            .test_support()
            .on_click(cx.listener(|this, _, w, cx| {
                let port: u16 = this
                    .field_val(PrefField::RpcPort, cx)
                    .trim()
                    .parse()
                    .unwrap_or(16800);
                let secret = this.field_val(PrefField::RpcSecret, cx);
                let host = this
                    .rpc_host
                    .read(cx)
                    .selected_value()
                    .cloned()
                    .unwrap_or_else(|| this.cfg_str("rpc-host", "127.0.0.1"));
                let url = build_rpc_url(&host, port, &secret);
                let ok = this.core.i18n().t("share.copied");
                toast::copy_text(&this.core, url, ok, w, cx);
            }))
            .render(palette, cx);
        section_card(
            IconName::Wrench,
            t.t("preferences.rpc"),
            v_flex()
                .gap(px(10.))
                .child(self.render_rpc_host_field(t, palette, cx))
                .child(
                    h_flex()
                        .gap(px(10.))
                        .child(div().flex_1().child(self.port_dice_row(
                            t.t("preferences.rpc-listen-port"),
                            PrefField::RpcPort,
                            "dice-rpc-port",
                            false,
                            palette,
                            cx,
                        )))
                        .child(div().flex_1().child(self.port_dice_row(
                            t.t("preferences.rpc-secret"),
                            PrefField::RpcSecret,
                            "dice-rpc-secret",
                            true,
                            palette,
                            cx,
                        ))),
                )
                .child(h_flex().justify_end().child(rpc_url_btn))
                .child(self.toggle_row(
                    &toggle(
                        "sw-rpc-any-dir",
                        "rpc-allow-any-dir",
                        "preferences.rpc-allow-any-dir",
                        Some("preferences.rpc-allow-any-dir-tips"),
                        false,
                    ),
                    t,
                    palette,
                    cx,
                ))
                .child(self.toggle_row(
                    &toggle(
                        "sw-pbh-enable",
                        "pbh-enable",
                        "preferences.pbh-enable",
                        Some("preferences.pbh-enable-tips"),
                        false,
                    ),
                    t,
                    palette,
                    cx,
                ))
                .child(
                    h_flex()
                        .gap(px(10.))
                        .child(div().flex_1().child(self.port_dice_row(
                            t.t("preferences.pbh-listen-port"),
                            PrefField::PbhPort,
                            "dice-pbh-port",
                            false,
                            palette,
                            cx,
                        )))
                        .child(div().flex_1().child(self.port_dice_row(
                            t.t("preferences.pbh-rpc-secret"),
                            PrefField::PbhSecret,
                            "dice-pbh-secret",
                            true,
                            palette,
                            cx,
                        ))),
                ),
            palette,
        )
    }

    fn render_advanced_system(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let (proto_col, cookie_btns) = self.render_protocols_and_cookies(t, palette, cx);
        v_flex()
            .gap(px(14.))
            .when(self.protocols.supported, |col| {
                col.child(section_card(
                    IconName::Link,
                    t.t("preferences.download-protocol"),
                    proto_col,
                    palette,
                ))
            })
            .child(section_card(
                IconName::ShieldAlert,
                t.t("preferences.cookies"),
                v_flex()
                    .gap(px(8.))
                    .child(self.input_box(
                        PrefField::CookieUrl,
                        "preferences.saved-cookies-host",
                        t,
                        palette,
                    ))
                    .child(cookie_btns),
                palette,
            ))
            .child(section_card(
                IconName::Settings2,
                t.t("preferences.port"),
                v_flex()
                    .gap(px(10.))
                    .child(
                        h_flex()
                            .gap(px(10.))
                            .child(div().flex_1().child(self.port_dice_row(
                                t.t("preferences.bt-port"),
                                PrefField::BtPort,
                                "dice-bt-port",
                                false,
                                palette,
                                cx,
                            )))
                            .child(div().flex_1().child(self.port_dice_row(
                                t.t("preferences.dht-port"),
                                PrefField::DhtPort,
                                "dice-dht-port",
                                false,
                                palette,
                                cx,
                            )))
                            .child(div().flex_1().child(self.port_dice_row(
                                t.t("preferences.ed2k-port"),
                                PrefField::Ed2kPort,
                                "dice-ed2k-port",
                                false,
                                palette,
                                cx,
                            ))),
                    )
                    .child(self.toggle_row(
                        &toggle(
                            "sw-ed2k-kad",
                            "ed2k-enable-kad",
                            "preferences.ed2k-enable-kad",
                            Some("preferences.ed2k-enable-kad-tips"),
                            true,
                        ),
                        t,
                        palette,
                        cx,
                    )),
                palette,
            ))
            .child(self.render_rpc_card(t, palette, cx))
            .child(self.render_developer_card(t, palette, cx))
    }

    fn run_reset(&mut self, act: PrefConfirmAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy != PrefBusy::Idle {
            return;
        }
        let prev = self.config.clone();
        self.busy = PrefBusy::Reset(act);
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move {
                match act {
                    PrefConfirmAction::ResetSession => c.reset_session().await,
                    PrefConfirmAction::FactoryReset => c.factory_reset().await,
                }
            },
            window,
            cx,
            move |v, res, w, cx| {
                v.busy = PrefBusy::Idle;
                v.confirm_action = None;
                let t = v.core.i18n();
                match res {
                    Ok(()) => {
                        if let Ok(fresh) = v.core.get_config() {
                            v.config = fresh;
                        }
                        if act == PrefConfirmAction::FactoryReset {
                            v.sync_fields_from_config(w, cx);
                            v.load_async_metadata(w, cx);
                        }
                        (v.on_config_changed)(w, cx);
                        let restart = act == PrefConfirmAction::FactoryReset
                            && classify_preference_effect(&prev, &v.config, false)
                                == PreferenceApplyEffect::AppRestartRequired;
                        if restart {
                            toast::info(t.t("app.update-relaunching"), w, cx);
                            if let Some(bus) = cx.try_global::<ShellBus>() {
                                bus.send(ShellCommand::RestartApp);
                            }
                        } else {
                            toast::success(t.t("preferences.save-success-message"), w, cx);
                        }
                    }
                    Err(e) => toast::error(e, w, cx),
                }
                cx.notify();
            },
        );
    }

    fn render_usenet_form(
        &self,
        form: &UsenetForm,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut sec_chips = h_flex().gap(px(6.));
        for sec in [
            UsenetSecurity::ImplicitTls,
            UsenetSecurity::StartTls,
            UsenetSecurity::Plain,
        ] {
            sec_chips = sec_chips.child(chip_btn(
                SharedString::from(format!("usenet-sec-{}", sec.as_str())),
                t.t(sec.label_key()),
                form.security == sec,
                false,
                palette,
                cx.listener(move |this, _, _, cx| {
                    if let Some(f) = &mut this.usenet_form {
                        f.security = sec;
                        cx.notify();
                    }
                }),
            ));
        }
        card_box(palette)
            .gap(px(8.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        div().flex_1().child(field_box(
                            t.t("preferences.usenet-profile-name"),
                            control_input(&form.name, palette)
                                .aria_label(t.t("preferences.usenet-profile-name")),
                            palette,
                        )),
                    )
                    .child(
                        div().flex_1().child(field_box(
                            t.t("preferences.usenet-profile-host"),
                            control_input(&form.host, palette)
                                .aria_label(t.t("preferences.usenet-profile-host")),
                            palette,
                        )),
                    )
                    .child(
                        div().w(px(84.)).child(field_box(
                            t.t("preferences.usenet-profile-port"),
                            control_input(&form.port, palette)
                                .aria_label(t.t("preferences.usenet-profile-port")),
                            palette,
                        )),
                    ),
            )
            .child(sec_chips)
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        div().flex_1().child(field_box(
                            t.t("preferences.usenet-username"),
                            control_input(&form.user, palette)
                                .aria_label(t.t("preferences.usenet-username")),
                            palette,
                        )),
                    )
                    .child(
                        div().flex_1().child(field_box(
                            t.t("preferences.usenet-password"),
                            control_input(&form.pass, palette)
                                .content_type(InputContentType::Password)
                                .mask_toggle()
                                .aria_label(t.t("preferences.usenet-password")),
                            palette,
                        )),
                    ),
            )
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        UiBtn::new("usenet-save-profile", t.t("app.save"))
                            .primary()
                            .loading(self.busy == PrefBusy::SaveUsenet)
                            .disabled(
                                self.busy != PrefBusy::Idle && self.busy != PrefBusy::SaveUsenet,
                            )
                            .on_click(cx.listener(|this, _, w, cx| this.save_usenet_form(w, cx)))
                            .render(palette, cx),
                    )
                    .child(
                        UiBtn::new("usenet-cancel-profile", t.t("app.cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.usenet_form = None;
                                cx.notify();
                            }))
                            .render(palette, cx),
                    ),
            )
    }

    fn render_usenet_profile_row(
        &self,
        prof: &UsenetProviderProfile,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let pid = prof.id.clone();
        let pid_rm = pid.clone();
        let p_test = prof.clone();
        let testing = self.busy == PrefBusy::TestUsenet(pid.clone());
        h_flex()
            .p(px(10.))
            .rounded(px(6.))
            .bg(palette.bg)
            .border_1()
            .border_color(palette.border)
            .justify_between()
            .items_center()
            .gap(px(8.))
            .child(
                v_flex()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_medium()
                            .text_color(palette.text_1)
                            .child(prof.name.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(palette.text_3)
                            .child(format!(
                                "{}:{} ({})",
                                prof.host, prof.port, prof.security_mode
                            )),
                    ),
            )
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(
                        UiBtn::new(
                            SharedString::from(format!("usenet-test-{pid}")),
                            t.t("preferences.usenet-test"),
                        )
                        .size(BtnSize::Xs)
                        .loading(testing)
                        .disabled(self.busy != PrefBusy::Idle && !testing)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            if this.busy != PrefBusy::Idle {
                                return;
                            }
                            this.busy = PrefBusy::TestUsenet(p_test.id.clone());
                            cx.notify();
                            let profile = p_test.clone();
                            spawn_core_result(
                                &this.core,
                                move |c| async move { c.usenet_test_profile(profile, None).await },
                                w,
                                cx,
                                |v, res, w, cx| {
                                    v.busy = PrefBusy::Idle;
                                    match res {
                                        Ok(m) => toast::success(m, w, cx),
                                        Err(e) => toast::error(e, w, cx),
                                    }
                                    cx.notify();
                                },
                            );
                        }))
                        .render(palette, cx),
                    )
                    .child(
                        UiBtn::new(
                            SharedString::from(format!("usenet-rm-{pid_rm}")),
                            t.t("preferences.usenet-remove"),
                        )
                        .danger()
                        .size(BtnSize::Xs)
                        .loading(self.busy == PrefBusy::RemoveUsenet(pid_rm.clone()))
                        .disabled(
                            self.busy != PrefBusy::Idle
                                && self.busy != PrefBusy::RemoveUsenet(pid_rm.clone()),
                        )
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.remove_usenet_profile(pid_rm.clone(), w, cx);
                        }))
                        .render(palette, cx),
                    ),
            )
    }

    fn render_usenet(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let profiles: Vec<UsenetProviderProfile> = self
            .config
            .get("usenet-profiles")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let mut list = v_flex().gap(px(8.));
        if profiles.is_empty() {
            list = list.child(
                div()
                    .text_size(px(12.))
                    .text_color(palette.text_3)
                    .child(format!(
                        "{} — {}",
                        t.t("preferences.usenet-no-profiles"),
                        t.t("preferences.usenet-no-profiles-tips")
                    )),
            );
        } else {
            for prof in &profiles {
                list = list.child(self.render_usenet_profile_row(prof, t, palette, cx));
            }
        }
        let form_ui = self
            .usenet_form
            .as_ref()
            .map(|f| self.render_usenet_form(f, t, palette, cx));
        let cleanup = self.cfg_str("usenet-cleanup-mode", "par2");
        let cleanup_row = h_flex()
            .gap(px(6.))
            .child(chip_btn(
                "usenet-clean-keep",
                t.t("preferences.usenet-cleanup-keep"),
                cleanup == "keep",
                false,
                palette,
                cx.listener(|this, _, w, cx| {
                    this.save_patch(json!({ "usenet-cleanup-mode": "keep" }), w, cx);
                }),
            ))
            .child(chip_btn(
                "usenet-clean-par2",
                t.t("preferences.usenet-cleanup-par2"),
                cleanup != "keep",
                false,
                palette,
                cx.listener(|this, _, w, cx| {
                    this.save_patch(json!({ "usenet-cleanup-mode": "par2" }), w, cx);
                }),
            ));

        v_flex()
            .gap(px(14.))
            .child(section_card(
                IconName::Radio,
                t.t("preferences.usenet-profiles"),
                v_flex()
                    .gap(px(10.))
                    .child(list)
                    .when(self.usenet_form.is_none(), |col| {
                        col.child(
                            h_flex().child(
                                UiBtn::new(
                                    "usenet-toggle-add",
                                    t.t("preferences.usenet-add-profile"),
                                )
                                .icon(IconName::Plus)
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.usenet_form_seq = this.usenet_form_seq.wrapping_add(1);
                                    this.usenet_form = Some(UsenetForm::new(
                                        this.usenet_form_seq,
                                        &this.core.i18n(),
                                        w,
                                        cx,
                                    ));
                                    cx.notify();
                                }))
                                .render(palette, cx),
                            ),
                        )
                    })
                    .when_some(form_ui, |col, f| col.child(f)),
                palette,
            ))
            .child(section_card(
                IconName::Eraser,
                t.t("preferences.usenet-cleanup"),
                cleanup_row,
                palette,
            ))
    }

    fn remove_usenet_profile(&mut self, pid: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy != PrefBusy::Idle {
            return;
        }
        self.busy = PrefBusy::RemoveUsenet(pid.clone());
        cx.notify();
        let next: Vec<UsenetProviderProfile> = self
            .config
            .get("usenet-profiles")
            .and_then(|v| serde_json::from_value::<Vec<UsenetProviderProfile>>(v.clone()).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|p| p.id != pid)
            .collect();
        spawn_core_result(
            &self.core,
            move |c| async move {
                c.save_preference(json!({ "usenet-profiles": next }), false)
                    .await?;
                Ok(c.usenet_remove_credentials(&pid).err())
            },
            window,
            cx,
            |v, res, w, cx| {
                v.busy = PrefBusy::Idle;
                match res {
                    Ok(cred_err) => {
                        if let Ok(fresh) = v.core.get_config() {
                            v.config = fresh;
                        }
                        (v.on_config_changed)(w, cx);
                        if let Some(err) = cred_err {
                            toast::warning(err, w, cx);
                        } else {
                            toast::success(
                                v.core.i18n().t("preferences.save-success-message"),
                                w,
                                cx,
                            );
                        }
                    }
                    Err(e) => toast::error(e, w, cx),
                }
                cx.notify();
            },
        );
    }

    fn save_usenet_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy != PrefBusy::Idle {
            return;
        }
        let Some(form) = &self.usenet_form else {
            return;
        };
        let form_gen = form.gen;
        let host = form.host.read(cx).value().trim().to_string();
        if host.is_empty() {
            toast::warning(
                self.core.i18n().t("preferences.usenet-validation-host"),
                window,
                cx,
            );
            return;
        }
        let name = first_non_empty(form.name.read(cx).value().trim().to_string(), host.clone());
        let port: u16 = form.port.read(cx).value().trim().parse().unwrap_or(563);
        let user = form.user.read(cx).value().to_string();
        let pass = form.pass.read(cx).value().to_string();
        let sec = form.security;
        let id = format!(
            "usenet-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(1)
        );
        if let Err(e) = self.core.usenet_save_credentials(
            &id,
            (!user.is_empty()).then_some(user),
            (!pass.is_empty()).then_some(pass),
        ) {
            toast::error(e, window, cx);
            return;
        }
        let mut cur: Vec<UsenetProviderProfile> = self
            .config
            .get("usenet-profiles")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        cur.push(UsenetProviderProfile {
            id: id.clone(),
            name,
            host,
            port,
            security_mode: sec.as_str().to_string(),
            enabled: true,
            priority: 0,
            max_connections: 8,
            allow_plain: sec == UsenetSecurity::Plain,
            deleted_at: None,
            updated_at: None,
        });
        self.busy = PrefBusy::SaveUsenet;
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move {
                match c
                    .save_preference(json!({ "usenet-profiles": cur }), false)
                    .await
                {
                    Ok(_) => Ok(()),
                    Err(e) => {
                        let _ = c.usenet_remove_credentials(&id);
                        Err(e)
                    }
                }
            },
            window,
            cx,
            move |v, res, w, cx| {
                v.busy = PrefBusy::Idle;
                match res {
                    Ok(()) => {
                        if v.usenet_form.as_ref().is_some_and(|f| f.gen == form_gen) {
                            v.usenet_form = None;
                        }
                        if let Ok(fresh) = v.core.get_config() {
                            v.config = fresh;
                        }
                        (v.on_config_changed)(w, cx);
                        toast::success(v.core.i18n().t("preferences.save-success-message"), w, cx);
                    }
                    Err(e) => toast::error(e, w, cx),
                }
                cx.notify();
            },
        );
    }

    fn run_sink_mutation<F, Fut>(&mut self, op: F, window: &mut Window, cx: &mut Context<Self>)
    where
        F: FnOnce(Arc<RisukoCore>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), String>> + Send + 'static,
    {
        spawn_core_result(&self.core, op, window, cx, |v, res, w, cx| match res {
            Ok(()) => {
                toast::success(v.core.i18n().t("preferences.save-success-message"), w, cx);
                v.load_async_metadata(w, cx);
            }
            Err(e) => toast::error(e, w, cx),
        });
    }

    fn render_sink_row(
        &self,
        sink: &UploadSinkRecord,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let sid = &sink.id;
        let is_def = self.default_sink_id.as_deref() == Some(sid.as_str());
        let testing = self.busy == PrefBusy::TestSink(sid.clone());
        let (s_test, s_def, s_del) = (sid.clone(), sid.clone(), sid.clone());
        h_flex()
            .p(px(10.))
            .rounded(px(6.))
            .bg(palette.bg)
            .border_1()
            .border_color(palette.border)
            .justify_between()
            .items_center()
            .gap(px(8.))
            .child(
                h_flex()
                    .gap(px(6.))
                    .items_center()
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_medium()
                            .text_color(palette.text_1)
                            .child(sink.label.clone()),
                    )
                    .when(is_def, |el| {
                        el.child(pill_badge(
                            t.t("cloudSinks.defaultBadge"),
                            palette.primary,
                            palette.primary_soft,
                        ))
                    }),
            )
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(
                        UiBtn::new(
                            SharedString::from(format!("sink-test-{sid}")),
                            t.t("cloudSinks.test"),
                        )
                        .size(BtnSize::Xs)
                        .loading(testing)
                        .disabled(self.busy != PrefBusy::Idle && !testing)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            if this.busy != PrefBusy::Idle {
                                return;
                            }
                            this.busy = PrefBusy::TestSink(s_test.clone());
                            cx.notify();
                            let id = s_test.clone();
                            spawn_core_result(
                                &this.core,
                                move |c| async move { c.test_upload_sink(&id).await },
                                w,
                                cx,
                                |v, res, w, cx| {
                                    v.busy = PrefBusy::Idle;
                                    match res {
                                        Ok(()) => toast::success(
                                            v.core.i18n().t("cloudSinks.testOk"),
                                            w,
                                            cx,
                                        ),
                                        Err(e) => toast::error(e, w, cx),
                                    }
                                    cx.notify();
                                },
                            );
                        }))
                        .render(palette, cx),
                    )
                    .when(!is_def, |row| {
                        row.child(
                            UiBtn::new(
                                SharedString::from(format!("sink-def-{sid}")),
                                t.t("cloudSinks.makeDefault"),
                            )
                            .size(BtnSize::Xs)
                            .on_click(cx.listener(move |this, _, w, cx| {
                                let id = s_def.clone();
                                this.run_sink_mutation(
                                    move |c| async move {
                                        c.set_default_upload_sink(Some(id)).await
                                    },
                                    w,
                                    cx,
                                );
                            }))
                            .render(palette, cx),
                        )
                    })
                    .child(
                        UiBtn::new(
                            SharedString::from(format!("sink-del-{sid}")),
                            t.t("cloudSinks.delete"),
                        )
                        .danger()
                        .size(BtnSize::Xs)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            let id = s_del.clone();
                            this.run_sink_mutation(
                                move |c| async move { c.remove_upload_sink(&id).await },
                                w,
                                cx,
                            );
                        }))
                        .render(palette, cx),
                    ),
            )
    }

    fn render_sink_form(
        &self,
        form: &SinkForm,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut kinds = h_flex().gap(px(6.));
        for (k, lbl) in [
            (SinkKindChoice::Webdav, "WebDAV"),
            (SinkKindChoice::S3, "S3"),
            (SinkKindChoice::Sftp, "SFTP"),
            (SinkKindChoice::Ftp, "FTP"),
        ] {
            kinds = kinds.child(chip_btn(
                SharedString::from(format!("sink-kind-{k:?}")),
                lbl,
                form.kind == k,
                false,
                palette,
                cx.listener(move |this, _, _, cx| {
                    if let Some(f) = &mut this.sink_form {
                        f.kind = k;
                        cx.notify();
                    }
                }),
            ));
        }
        card_box(palette)
            .gap(px(8.))
            .child(kinds)
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(div().flex_1().child(field_box(
                        t.t("cloudSinks.label"),
                        control_input(&form.label, palette).aria_label(t.t("cloudSinks.label")),
                        palette,
                    )))
                    .child(
                        div().flex_1().child(field_box(
                            t.t("cloudSinks.endpoint"),
                            control_input(&form.endpoint, palette)
                                .aria_label(t.t("cloudSinks.endpoint")),
                            palette,
                        )),
                    ),
            )
            .when(form.kind == SinkKindChoice::S3, |c| {
                c.child(field_box(
                    t.t("cloudSinks.s3Bucket"),
                    control_input(&form.bucket, palette).aria_label(t.t("cloudSinks.s3Bucket")),
                    palette,
                ))
            })
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(div().flex_1().child(field_box(
                        t.t("cloudSinks.username"),
                        control_input(&form.user, palette).aria_label(t.t("cloudSinks.username")),
                        palette,
                    )))
                    .child(
                        div().flex_1().child(field_box(
                            t.t("cloudSinks.password"),
                            control_input(&form.pass, palette)
                                .content_type(InputContentType::Password)
                                .mask_toggle()
                                .aria_label(t.t("cloudSinks.password")),
                            palette,
                        )),
                    ),
            )
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        UiBtn::new("sink-save-btn", t.t("cloudSinks.save"))
                            .primary()
                            .on_click(cx.listener(|this, _, w, cx| this.save_sink_form(w, cx)))
                            .render(palette, cx),
                    )
                    .child(
                        UiBtn::new("sink-cancel-btn", t.t("cloudSinks.cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sink_form = None;
                                cx.notify();
                            }))
                            .render(palette, cx),
                    ),
            )
    }

    fn render_cloud_sinks(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let mut list = v_flex().gap(px(8.));
        if self.upload_sinks.is_empty() {
            list = list.child(
                div()
                    .text_size(px(12.))
                    .text_color(palette.text_3)
                    .child(format!(
                        "{} — {}",
                        t.t("cloudSinks.empty"),
                        t.t("cloudSinks.emptyHint")
                    )),
            );
        } else {
            for sink in &self.upload_sinks {
                list = list.child(self.render_sink_row(sink, t, palette, cx));
            }
        }
        let form_ui = self
            .sink_form
            .as_ref()
            .map(|f| self.render_sink_form(f, t, palette, cx));

        v_flex()
            .gap(px(14.))
            .child(section_card(
                IconName::Cloud,
                t.t("cloudSinks.sinks"),
                v_flex()
                    .gap(px(10.))
                    .child(list)
                    .when(self.sink_form.is_none(), |col| {
                        col.child(
                            h_flex().child(
                                UiBtn::new("sink-toggle-add", t.t("cloudSinks.addSink"))
                                    .icon(IconName::Plus)
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.sink_form =
                                            Some(SinkForm::new(&this.core.i18n(), w, cx));
                                        cx.notify();
                                    }))
                                    .render(palette, cx),
                            ),
                        )
                    })
                    .when_some(form_ui, |col, f| col.child(f)),
                palette,
            ))
            .child(section_card(
                IconName::ListChecks,
                t.t("cloudSinks.rules"),
                div().text_size(px(12.)).text_color(palette.text_3).child(
                    if self.upload_rules.is_empty() {
                        t.t("cloudSinks.rulesEmpty")
                    } else {
                        format!("{} rule(s)", self.upload_rules.len())
                    },
                ),
                palette,
            ))
            .child(section_card(
                IconName::Files,
                t.t("cloudSinks.recentJobs"),
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_size(px(12.)).text_color(palette.text_3).child(
                        if self.upload_jobs_count == 0 {
                            t.t("cloudSinks.noJobs")
                        } else {
                            format!("{} job(s)", self.upload_jobs_count)
                        },
                    ))
                    .when(self.upload_jobs_count > 0, |row| {
                        row.child(
                            UiBtn::new("sink-clear-jobs", t.t("cloudSinks.clearHistory"))
                                .size(BtnSize::Xs)
                                .on_click(cx.listener(|this, _, w, cx| {
                                    spawn_core(
                                        &this.core,
                                        |c| async move { c.clear_upload_history().await },
                                        w,
                                        cx,
                                        |v, _, w, cx| {
                                            toast::info(
                                                v.core.i18n().t("cloudSinks.clearHistory"),
                                                w,
                                                cx,
                                            );
                                            v.load_async_metadata(w, cx);
                                        },
                                    );
                                }))
                                .render(palette, cx),
                        )
                    }),
                palette,
            ))
    }

    fn save_sink_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.sink_form else { return };
        let label = form.label.read(cx).value().trim().to_string();
        let ep = form.endpoint.read(cx).value().trim().to_string();
        if label.is_empty() || ep.is_empty() {
            toast::warning(
                self.core.i18n().t("cloudSinks.errLabelRequired"),
                window,
                cx,
            );
            return;
        }
        let user = form.user.read(cx).value().to_string();
        let pass = form.pass.read(cx).value().to_string();
        let bucket = form.bucket.read(cx).value().trim().to_string();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let config = match form.kind {
            SinkKindChoice::Webdav => SinkConfig::Webdav(WebdavConfig {
                endpoint: ep,
                base_path: String::new(),
                username: user,
                password: pass,
                insecure: false,
            }),
            SinkKindChoice::S3 => SinkConfig::S3(S3Config {
                endpoint: ep,
                region: "auto".into(),
                bucket,
                access_key_id: user,
                secret_access_key: pass,
                prefix: String::new(),
                force_path_style: true,
            }),
            SinkKindChoice::Sftp => SinkConfig::Sftp(SftpConfig {
                host: ep,
                port: 22,
                username: user,
                password: pass,
                private_key: String::new(),
                base_path: String::new(),
            }),
            SinkKindChoice::Ftp => SinkConfig::Ftp(FtpConfig {
                host: ep,
                port: 21,
                username: user,
                password: pass,
                base_path: String::new(),
                secure: false,
                insecure: false,
            }),
        };
        let record = UploadSinkRecord {
            id: String::new(),
            label,
            config,
            post_action: PostUploadAction::Keep,
            move_target: None,
            created_at: now,
            last_used_at: None,
        };
        spawn_core_result(
            &self.core,
            move |c| async move { c.add_upload_sink(record, None).await },
            window,
            cx,
            |v, res, w, cx| match res {
                Ok(_) => {
                    v.sink_form = None;
                    toast::success(v.core.i18n().t("preferences.save-success-message"), w, cx);
                    v.load_async_metadata(w, cx);
                    cx.notify();
                }
                Err(e) => toast::error(e, w, cx),
            },
        );
    }

    fn render_sync_auth_row(
        &self,
        auth: &risuko_core::cloud_auth::AuthStateSnapshot,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        if auth.is_logged_in {
            let name = auth
                .user
                .as_ref()
                .and_then(|u| u.email.clone().or_else(|| u.github_username.clone()))
                .unwrap_or_default();
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_medium()
                        .text_color(palette.text_1)
                        .child(name),
                )
                .child(
                    UiBtn::new("pref-logout-btn", t.t("sync.logout"))
                        .danger()
                        .size(BtnSize::Xs)
                        .on_click(cx.listener(|this, _, w, cx| {
                            spawn_core_result(
                                &this.core,
                                |c| async move { c.logout().await },
                                w,
                                cx,
                                |v, res, w, cx| {
                                    match res {
                                        Ok(()) => {
                                            toast::info(v.core.i18n().t("sync.logout"), w, cx)
                                        }
                                        Err(e) => toast::error(e, w, cx),
                                    }
                                    cx.notify();
                                },
                            );
                        }))
                        .render(palette, cx),
                )
        } else {
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette.text_2)
                        .child(t.t("sync.cloud-sync-login-required")),
                )
                .child(
                    UiBtn::new("pref-login-btn", t.t("sync.login"))
                        .primary()
                        .on_click(cx.listener(|this, _, w, cx| (this.on_open_login)(w, cx)))
                        .render(palette, cx),
                )
        }
    }

    fn render_sync_account_card(
        &self,
        auth: &risuko_core::cloud_auth::AuthStateSnapshot,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let server_url = self.field_val(PrefField::SyncServer, cx);
        let unencrypted = server_url
            .trim()
            .to_ascii_lowercase()
            .starts_with("http://");
        section_card(
            IconName::Users,
            t.t("sync.cloud-sync"),
            v_flex()
                .gap(px(10.))
                .child(self.render_sync_auth_row(auth, t, palette, cx))
                .child(
                    h_flex()
                        .gap(px(6.))
                        .child(div().flex_1().child(self.input_box(
                            PrefField::SyncServer,
                            "sync.cloud-sync-server-url",
                            t,
                            palette,
                        )))
                        .child(
                            div().pt(px(20.)).child(
                                UiBtn::new("sync-save-url", t.t("app.save"))
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        let url = this
                                            .field_val(PrefField::SyncServer, cx)
                                            .trim()
                                            .to_string();
                                        this.save_patch(
                                            json!({ "cloud-sync-server-url": url }),
                                            w,
                                            cx,
                                        );
                                    }))
                                    .render(palette, cx),
                            ),
                        ),
                )
                .when(unencrypted, |col| {
                    col.child(status_banner(
                        t.t("sync.cloud-sync-server-url-unencrypted"),
                        true,
                        palette,
                    ))
                })
                .child(self.toggle_row(
                    &toggle(
                        "sw-auto-sync",
                        "cloud-sync-auto",
                        "sync.cloud-sync-auto",
                        Some("sync.cloud-sync-auto-description"),
                        false,
                    ),
                    t,
                    palette,
                    cx,
                )),
            palette,
        )
    }

    fn render_sync(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let auth = self.core.auth_snapshot();
        let all_cats = all_sync_category_ids();
        let selected: BTreeSet<String> = self
            .config
            .get("cloud-sync-categories")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_else(|| all_cats.iter().cloned().collect());

        let mut cat_grid = h_flex().flex_wrap().gap(px(8.));
        for cat in &all_cats {
            let c_id = cat.clone();
            cat_grid = cat_grid.child(
                Checkbox::new(SharedString::from(format!("sync-cat-{cat}")))
                    .checked(selected.contains(cat))
                    .label(t.t(&format!("sync.category-{cat}")))
                    .on_click(cx.listener(move |this, val: &bool, w, cx| {
                        this.save_pending_patch(
                            PendingPatch::SyncCategory {
                                id: c_id.clone(),
                                enabled: *val,
                            },
                            w,
                            cx,
                        );
                    })),
            );
        }

        let pushing = self.busy == PrefBusy::CloudPush;
        let pulling = self.busy == PrefBusy::CloudPull;
        v_flex()
            .gap(px(14.))
            .child(self.render_sync_account_card(&auth, t, palette, cx))
            .child(section_card(
                IconName::ListChecks,
                t.t("sync.cloud-sync-categories"),
                v_flex()
                    .gap(px(10.))
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .child(
                                UiBtn::new("sync-cat-all", t.t("sync.cloud-sync-select-all"))
                                    .size(BtnSize::Xs)
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        this.save_patch(json!({ "cloud-sync-categories": all_cats.clone() }), w, cx);
                                    }))
                                    .render(palette, cx),
                            )
                            .child(
                                UiBtn::new("sync-cat-none", t.t("sync.cloud-sync-deselect-all"))
                                    .size(BtnSize::Xs)
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.save_patch(json!({ "cloud-sync-categories": Vec::<String>::new() }), w, cx);
                                    }))
                                    .render(palette, cx),
                            ),
                    )
                    .child(cat_grid),
                palette,
            ))
            .child(section_card(
                IconName::Cloud,
                t.t("sync.cloud-sync-actions"),
                h_flex()
                    .gap(px(8.))
                    .child(
                        UiBtn::new("pref-sync-push", t.t("sync.cloud-sync-push"))
                            .primary()
                            .loading(pushing)
                            .disabled(!auth.is_logged_in || (self.busy != PrefBusy::Idle && !pushing))
                            .on_click(cx.listener(|this, _, w, cx| this.run_cloud_sync(true, w, cx)))
                            .render(palette, cx),
                    )
                    .child(
                        UiBtn::new("pref-sync-pull", t.t("sync.cloud-sync-pull"))
                            .loading(pulling)
                            .disabled(!auth.is_logged_in || (self.busy != PrefBusy::Idle && !pulling))
                            .on_click(cx.listener(|this, _, w, cx| this.run_cloud_sync(false, w, cx)))
                            .render(palette, cx),
                    ),
                palette,
            ))
    }

    fn run_cloud_sync(&mut self, push: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy != PrefBusy::Idle {
            return;
        }
        self.busy = if push {
            PrefBusy::CloudPush
        } else {
            PrefBusy::CloudPull
        };
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move { c.sync_now(!push).await },
            window,
            cx,
            move |v, res, w, cx| {
                v.busy = PrefBusy::Idle;
                let t = v.core.i18n();
                match res {
                    Ok(_) => {
                        if !push {
                            if let Ok(fresh) = v.core.get_config() {
                                v.config = fresh;
                            }
                            v.sync_fields_from_config(w, cx);
                            (v.on_config_changed)(w, cx);
                        }
                        toast::success(t.t("sync.cloud-sync-success"), w, cx);
                    }
                    Err(e) => toast::error(e, w, cx),
                }
                cx.notify();
            },
        );
    }
}

fn switch_row(
    id: impl Into<SharedString>,
    label: String,
    desc: Option<String>,
    checked: bool,
    palette: RisukoPalette,
    on_click: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> Div {
    let id = id.into();
    h_flex()
        .items_start()
        .justify_between()
        .gap(px(12.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(palette.text_1)
                        .child(label),
                )
                .when_some(desc, |c, d| {
                    c.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(palette.text_3)
                            .child(d),
                    )
                }),
        )
        .child(Switch::new(id).checked(checked).on_click(on_click))
}

fn section_card(
    icon: IconName,
    title: String,
    content: impl IntoElement,
    palette: RisukoPalette,
) -> Div {
    card_box(palette)
        .gap(px(10.))
        .child(
            h_flex()
                .items_center()
                .gap(px(7.))
                .child(Icon::new(icon).size(px(14.)).text_color(palette.primary))
                .child(field_label(title, palette)),
        )
        .child(content)
}

fn random_port() -> String {
    let hex = risuko_engine::config::generate_rpc_secret();
    let n = u32::from_str_radix(&hex[..8], 16).unwrap_or(16800);
    (10000 + (n % 50000)).to_string()
}

fn textarea_box(label: String, state: &Entity<TextareaState>, palette: RisukoPalette) -> Div {
    field_box(
        label.clone(),
        control_textarea(state, palette)
            .text_size(px(14.))
            .aria_label(label),
        palette,
    )
}

fn first_non_empty(a: String, b: String) -> String {
    if a.is_empty() {
        b
    } else {
        a
    }
}

impl PreferencesView {
    fn render_search_results(
        &self,
        query: &str,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let hits = risuko_core::search_index::search_preferences(query, t, true);
        let mut col = v_flex().id("pref-search-results").gap(px(6.));
        if hits.is_empty() {
            col = col.child(
                div()
                    .text_size(px(12.5))
                    .text_color(palette.text_3)
                    .child(t.t("preferences.search-no-results")),
            );
        } else {
            for hit in hits {
                let target_tab = hit.tab;
                col = col.child(
                    h_flex()
                        .id(SharedString::from(format!("pref-hit-{}", hit.id)))
                        .px(px(12.))
                        .py(px(8.))
                        .rounded(px(6.))
                        .bg(palette.surface_1)
                        .border_1()
                        .border_color(palette.border)
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.surface_2))
                        .justify_between()
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.tab = target_tab;
                            this.search_input.update(cx, |s, cx| s.set_value("", w, cx));
                            cx.notify();
                        }))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(palette.text_1)
                                .child(hit.label),
                        )
                        .child(pill_badge(
                            t.t(tab_meta(target_tab).1),
                            palette.text_2,
                            palette.surface_2,
                        )),
                );
            }
        }
        col.test_support().into_any_element()
    }

    fn render_footer(
        &self,
        mx: gpui_kit::Pixels,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        h_flex()
            .px(mx)
            .py(px(10.))
            .border_t_1()
            .border_color(palette.border)
            .justify_end()
            .gap(px(8.))
            .child(
                UiBtn::new("pref-discard-all", t.t("preferences.discard"))
                    .on_click(cx.listener(|this, _, w, cx| {
                        if let Ok(fresh) = this.core.get_config() {
                            this.config = fresh;
                        }
                        this.sync_fields_from_config(w, cx);
                        toast::info(this.core.i18n().t("preferences.discard"), w, cx);
                        cx.notify();
                    }))
                    .render(palette, cx),
            )
            .child(
                UiBtn::new("pref-save-all", t.t("preferences.save"))
                    .primary()
                    .loading(self.busy == PrefBusy::Saving)
                    .disabled(self.busy != PrefBusy::Idle && self.busy != PrefBusy::Saving)
                    .test_support()
                    .on_click(cx.listener(|this, _, w, cx| this.save_form_inputs(w, cx)))
                    .render(palette, cx),
            )
    }
}

impl Render for PreferencesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let win_w = window.viewport_size().width;
        let mx = if win_w < px(568.) { px(16.) } else { px(36.) };
        let query = self.search_input.read(cx).value().trim().to_string();
        let has_search = !query.is_empty();
        let (body_tab, opacity, offset) = page_swap("pref-tab-content", self.tab, window, cx);

        let search_box = div()
            .id("pref-search-input")
            .w(px(280.))
            .max_w_full()
            .child(search_input(&self.search_input, palette, 32.))
            .test_support()
            .into_any_element();

        let header = mo_enter(
            page_header(
                "pref-page-title",
                t.t("subnav.preferences"),
                None,
                Some(search_box),
                win_w,
                palette,
            ),
            "preferences-header",
            EnterPreset::HeaderEnter,
            cx,
        );

        let mut tab_strip = h_flex().mx(mx).py(px(8.)).gap(px(4.)).flex_wrap();
        for tb in ALL_TABS {
            let (id, key) = tab_meta(tb);
            tab_strip = tab_strip.child(chip_btn(
                id,
                t.t(key),
                self.tab == tb,
                true,
                palette,
                cx.listener(move |this, _, _, cx| {
                    this.tab = tb;
                    this.confirm_action = None;
                    cx.notify();
                }),
            ));
        }

        let content = if has_search {
            self.render_search_results(&query, &t, palette, cx)
        } else {
            let body = match body_tab {
                PreferenceTab::Basic => self.render_basic(&t, palette, cx),
                PreferenceTab::Appearance => self.render_appearance(&t, palette, window, cx),
                PreferenceTab::Advanced => v_flex()
                    .gap(px(14.))
                    .child(self.render_advanced_network(&t, palette, cx))
                    .child(self.render_advanced_system(&t, palette, cx)),
                PreferenceTab::Usenet => self.render_usenet(&t, palette, cx),
                PreferenceTab::CloudSinks => self.render_cloud_sinks(&t, palette, cx),
                PreferenceTab::Sync => self.render_sync(&t, palette, cx),
            };
            body.into_any_element()
        };

        let show_footer = matches!(self.tab, PreferenceTab::Basic | PreferenceTab::Advanced);
        v_flex()
            .id("preferences-view")
            .flex_1()
            .min_h_0()
            .w_full()
            .child(header)
            .child(tab_strip)
            .child(
                v_flex()
                    .id(SharedString::from(format!(
                        "pref-scroll-{body_tab:?}-{has_search}"
                    )))
                    .relative()
                    .when(!has_search, |el| el.top(offset).opacity(opacity))
                    .flex_1()
                    .overflow_y_scroll()
                    .px(mx)
                    .pb(px(20.))
                    .child(content)
                    .when(!has_search && body_tab != self.tab, |el| {
                        el.child(div().absolute().inset_0().occlude())
                    }),
            )
            .when(show_footer, |col| {
                col.child(self.render_footer(mx, &t, palette, cx))
            })
            .test_support()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{classify_preference_effect, PreferenceApplyEffect};

    #[test]
    fn classifies_live_engine_and_app_restart_preferences() {
        let prev = json!({
            "theme": "light",
            "hide-app-menu": false,
            "rpc-listen-port": 16800,
        });
        assert_eq!(
            classify_preference_effect(&prev, &json!({ "theme": "dark" }), false),
            PreferenceApplyEffect::Live
        );
        assert_eq!(
            classify_preference_effect(&prev, &json!({ "rpc-listen-port": 16801 }), true),
            PreferenceApplyEffect::EngineRestarted
        );
        assert_eq!(
            classify_preference_effect(&prev, &json!({ "hide-app-menu": true }), false),
            PreferenceApplyEffect::AppRestartRequired
        );
        assert_eq!(
            classify_preference_effect(&prev, &json!({ "hide-app-menu": false }), false),
            PreferenceApplyEffect::Live
        );
    }
}
