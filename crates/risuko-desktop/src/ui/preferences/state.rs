use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::component::select::SelectState;
use gpui_kit::component::IndexPath;
use gpui_kit::{App, AppContext as _, Entity, Window};
use risuko_core::cloud_auth::normalize_sync_server_url;
use risuko_core::engine::upload::{PostUploadAction, SinkConfig, UploadRule, UploadSinkRecord};
use risuko_core::engine::usenet::UsenetProviderProfile;
use risuko_core::i18n::{I18n, AVAILABLE_LOCALES};
use risuko_core::preferences::{
    default_usenet_archive_limits, new_uuid_v4, resolve_doh_provider, UsenetArchiveLimits,
    DOH_PROVIDERS,
};
use risuko_core::search_index::PreferenceTab;
use risuko_engine::config::defaults::DEFAULT_SEED_RATIO;
use serde_json::Value;

use crate::ui::Choice;

use super::helpers::{
    cfg_bool, cfg_str, cfg_str_list, cfg_u64, comma_to_lines, proxy_bool, proxy_str,
    split_speed_limit, SpeedUnit, DEFAULT_CLIPBOARD_EXTENSIONS, DEFAULT_ED2K_SERVERS,
    FILE_CATEGORIES, GIB, PROXY_SCOPES,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsenetCleanupMode {
    KeepAll,
    DeletePar2,
}

impl UsenetCleanupMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::KeepAll => "keep-all",
            Self::DeletePar2 => "delete-par2",
        }
    }

    pub fn from_config(raw: &str) -> Self {
        if raw.starts_with("delete-par2") {
            Self::DeletePar2
        } else {
            Self::KeepAll
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsenetSecurityMode {
    ImplicitTls,
    StartTls,
    Plain,
}

impl UsenetSecurityMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ImplicitTls => "implicit-tls",
            Self::StartTls => "starttls",
            Self::Plain => "plain",
        }
    }

    pub fn from_str_val(raw: &str) -> Self {
        match raw {
            "starttls" => Self::StartTls,
            "plain" => Self::Plain,
            _ => Self::ImplicitTls,
        }
    }

    pub fn standard_port(self) -> u16 {
        match self {
            Self::ImplicitTls => 563,
            Self::StartTls | Self::Plain => 119,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsenetAuthMode {
    Credentials,
    Anonymous,
}

impl UsenetAuthMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Credentials => "credentials",
            Self::Anonymous => "anonymous",
        }
    }

    pub fn from_str_val(raw: &str) -> Self {
        if raw == "anonymous" {
            Self::Anonymous
        } else {
            Self::Credentials
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SinkProtocol {
    Webdav,
    S3,
    Sftp,
    Ftp,
}

impl SinkProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Webdav => "webdav",
            Self::S3 => "s3",
            Self::Sftp => "sftp",
            Self::Ftp => "ftp",
        }
    }

    pub fn from_str_val(raw: &str) -> Self {
        match raw {
            "s3" => Self::S3,
            "sftp" => Self::Sftp,
            "ftp" => Self::Ftp,
            _ => Self::Webdav,
        }
    }

    pub fn from_config(cfg: &SinkConfig) -> Self {
        match cfg {
            SinkConfig::Webdav(_) => Self::Webdav,
            SinkConfig::S3(_) => Self::S3,
            SinkConfig::Sftp(_) => Self::Sftp,
            SinkConfig::Ftp(_) => Self::Ftp,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostActionChoice {
    Keep,
    Trash,
    Move,
}

impl PostActionChoice {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Trash => "trash",
            Self::Move => "move",
        }
    }

    pub fn from_str_val(raw: &str) -> Self {
        match raw {
            "trash" => Self::Trash,
            "move" => Self::Move,
            _ => Self::Keep,
        }
    }

    pub fn to_engine(self) -> PostUploadAction {
        match self {
            Self::Keep => PostUploadAction::Keep,
            Self::Trash => PostUploadAction::Trash,
            Self::Move => PostUploadAction::Move,
        }
    }

    pub fn from_engine(a: PostUploadAction) -> Self {
        match a {
            PostUploadAction::Keep => Self::Keep,
            PostUploadAction::Trash => Self::Trash,
            PostUploadAction::Move => Self::Move,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerCheckState {
    Idle,
    Checking,
    Connected,
    Unreachable,
}

#[derive(Debug, Clone)]
pub enum UnsavedLeaveTarget {
    Tab(PreferenceTab),
    SearchJump { tab: PreferenceTab, target: String },
    NavSection(crate::ui::NavSection),
}

#[derive(Debug, Clone)]
pub enum ScriptApprovalNext {
    SavePatch(Value),
    RunTest { timeout_ms: u64 },
}

#[derive(Debug, Clone)]
pub enum PrefModal {
    None,
    UnsavedChanges(UnsavedLeaveTarget),
    ConfirmP2pProxyRestart {
        patch: Value,
    },
    ApproveCompletionScript {
        command: String,
        args: String,
        next: ScriptApprovalNext,
    },
    ConfirmResetSession,
    ConfirmFactoryReset,
    ConfirmClearCookies,
    ConfirmRemoveUsenet(UsenetProviderProfile),
    ConfirmRemoveSink(UploadSinkRecord),
    ConfirmRemoveRule(UploadRule),
    UsenetProfile,
    CloudSink,
    CloudRule,
}

#[derive(Clone)]
pub struct RoutingRuleDraft {
    pub id: String,
    pub pattern: Entity<InputState>,
    pub label: Entity<InputState>,
    pub dir: Entity<InputState>,
    pub enabled: bool,
}

#[derive(Clone)]
pub struct UploadJobRow {
    pub id: String,
    pub status: String,
    pub name: String,
    pub uploaded: u64,
    pub size: u64,
}

pub struct BasicInputs {
    pub dir: Entity<InputState>,
    pub dl_limit: Entity<InputState>,
    pub ul_limit: Entity<InputState>,
    pub bt_ul_limit: Entity<InputState>,
    pub seed_ratio: Entity<InputState>,
    pub seed_time: Entity<InputState>,
    pub max_concurrent: Entity<InputState>,
    pub split: Entity<InputState>,
    pub retry_interval: Entity<InputState>,
    pub retry_max_attempts: Entity<InputState>,
    pub worker_max_retries: Entity<InputState>,
    pub low_speed_threshold: Entity<InputState>,
    pub clipboard_extensions: Entity<TextareaState>,
}

pub struct BasicSelects {
    pub language: Entity<SelectState<Vec<Choice<String>>>>,
    pub run_mode: Entity<SelectState<Vec<Choice<String>>>>,
    pub dl_unit: Entity<SelectState<Vec<Choice<String>>>>,
    pub ul_unit: Entity<SelectState<Vec<Choice<String>>>>,
    pub bt_ul_unit: Entity<SelectState<Vec<Choice<String>>>>,
    pub retry_strategy: Entity<SelectState<Vec<Choice<String>>>>,
    pub font_family: Entity<SelectState<Vec<Choice<String>>>>,
}

pub struct AdvancedInputs {
    pub script_cmd: Entity<InputState>,
    pub script_args: Entity<InputState>,
    pub script_timeout: Entity<InputState>,
    pub http_proxy_server: Entity<InputState>,
    pub http_proxy_bypass: Entity<TextareaState>,
    pub p2p_tcp_server: Entity<InputState>,
    pub p2p_tcp_bypass: Entity<TextareaState>,
    pub p2p_udp_server: Entity<InputState>,
    pub p2p_udp_bypass: Entity<TextareaState>,
    pub doh_url: Entity<InputState>,
    pub doh_bootstrap: Entity<InputState>,
    pub bt_tracker: Entity<TextareaState>,
    pub bt_max_peers: Entity<InputState>,
    pub bt_max_outstanding: Entity<InputState>,
    pub bt_max_connections: Entity<InputState>,
    pub bt_ban_strikes: Entity<InputState>,
    pub bt_upnp_lease: Entity<InputState>,
    pub connect_timeout: Entity<InputState>,
    pub nzb_body_timeout: Entity<InputState>,
    pub lowest_speed_limit: Entity<InputState>,
    pub lowest_speed_timeout: Entity<InputState>,
    pub ed2k_server: Entity<TextareaState>,
    pub ed2k_kad_port: Entity<InputState>,
    pub slsk_username: Entity<InputState>,
    pub slsk_password: Entity<InputState>,
    pub slsk_server: Entity<InputState>,
    pub slsk_port: Entity<InputState>,
    pub slsk_slots: Entity<InputState>,
    pub slsk_queue: Entity<InputState>,
    pub slsk_dir: Entity<InputState>,
    pub slsk_share_dirs: Entity<TextareaState>,
    pub ftp_user: Entity<InputState>,
    pub ftp_passwd: Entity<InputState>,
    pub sftp_private_key: Entity<InputState>,
    pub sftp_passphrase: Entity<InputState>,
    pub media_format: Entity<InputState>,
    pub rpc_port: Entity<InputState>,
    pub rpc_secret: Entity<InputState>,
    pub pbh_port: Entity<InputState>,
    pub pbh_secret: Entity<InputState>,
    pub bt_port: Entity<InputState>,
    pub dht_port: Entity<InputState>,
    pub ed2k_port: Entity<InputState>,
    pub user_agent: Entity<TextareaState>,
    pub load_cookies: Entity<InputState>,
    pub netrc_path: Entity<InputState>,
    pub engine_overrides: Entity<TextareaState>,
    pub sync_server: Entity<InputState>,
}

pub struct AdvancedSelects {
    pub doh_provider: Entity<SelectState<Vec<Choice<String>>>>,
    pub bt_encryption: Entity<SelectState<Vec<Choice<String>>>>,
    pub uri_selector: Entity<SelectState<Vec<Choice<String>>>>,
    pub file_allocation: Entity<SelectState<Vec<Choice<String>>>>,
    pub m3u8_format: Entity<SelectState<Vec<Choice<String>>>>,
    pub rpc_host: Entity<SelectState<Vec<Choice<String>>>>,
    pub log_level: Entity<SelectState<Vec<Choice<String>>>>,
    pub usenet_cleanup: Entity<SelectState<Vec<Choice<String>>>>,
}

pub struct UsenetDialogInputs {
    pub name: Entity<InputState>,
    pub host: Entity<InputState>,
    pub port: Entity<InputState>,
    pub username: Entity<InputState>,
    pub password: Entity<InputState>,
    pub priority: Entity<InputState>,
    pub max_connections: Entity<InputState>,
    pub security_select: Entity<SelectState<Vec<Choice<String>>>>,
    pub auth_select: Entity<SelectState<Vec<Choice<String>>>>,
    pub limit_max_entries: Entity<InputState>,
    pub limit_max_expanded: Entity<InputState>,
    pub limit_max_entry: Entity<InputState>,
    pub limit_max_ratio: Entity<InputState>,
    pub limit_free_reserve: Entity<InputState>,
    pub limit_max_hours: Entity<InputState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsenetDialogMode {
    Create,
    Edit,
}

pub struct UsenetDialogState {
    pub id: String,
    pub mode: UsenetDialogMode,
    pub security: UsenetSecurityMode,
    pub auth: UsenetAuthMode,
    pub enabled: bool,
    pub allow_plain: bool,
    pub saving: bool,
    pub error: Option<String>,
}

impl Default for UsenetDialogState {
    fn default() -> Self {
        Self {
            id: new_uuid_v4(),
            mode: UsenetDialogMode::Create,
            security: UsenetSecurityMode::ImplicitTls,
            auth: UsenetAuthMode::Credentials,
            enabled: true,
            allow_plain: false,
            saving: false,
            error: None,
        }
    }
}

pub struct SinkDialogInputs {
    pub label: Entity<InputState>,
    pub protocol_select: Entity<SelectState<Vec<Choice<String>>>>,
    pub saved_login_select: Entity<SelectState<Vec<Choice<String>>>>,
    pub webdav_endpoint: Entity<InputState>,
    pub webdav_base_path: Entity<InputState>,
    pub webdav_user: Entity<InputState>,
    pub webdav_pass: Entity<InputState>,
    pub s3_endpoint: Entity<InputState>,
    pub s3_region: Entity<InputState>,
    pub s3_bucket: Entity<InputState>,
    pub s3_access_key: Entity<InputState>,
    pub s3_secret_key: Entity<InputState>,
    pub s3_prefix: Entity<InputState>,
    pub sftp_host: Entity<InputState>,
    pub sftp_port: Entity<InputState>,
    pub sftp_user: Entity<InputState>,
    pub sftp_pass: Entity<InputState>,
    pub sftp_base_path: Entity<InputState>,
    pub sftp_private_key: Entity<TextareaState>,
    pub ftp_host: Entity<InputState>,
    pub ftp_port: Entity<InputState>,
    pub ftp_user: Entity<InputState>,
    pub ftp_pass: Entity<InputState>,
    pub ftp_base_path: Entity<InputState>,
    pub post_action_select: Entity<SelectState<Vec<Choice<String>>>>,
    pub move_target: Entity<InputState>,
}

pub struct SinkDialogState {
    pub editing_id: Option<String>,
    pub protocol: SinkProtocol,
    pub login_from: String,
    pub post_action: PostActionChoice,
    pub flags: BTreeSet<&'static str>,
    pub saving: bool,
    pub error: Option<String>,
}

impl Default for SinkDialogState {
    fn default() -> Self {
        Self {
            editing_id: None,
            protocol: SinkProtocol::Webdav,
            login_from: String::new(),
            post_action: PostActionChoice::Keep,
            flags: BTreeSet::new(),
            saving: false,
            error: None,
        }
    }
}

pub struct RuleDialogInputs {
    pub label: Entity<InputState>,
    pub sink_select: Entity<SelectState<Vec<Choice<String>>>>,
    pub extensions: Entity<InputState>,
    pub min_size_mb: Entity<InputState>,
    pub max_size_mb: Entity<InputState>,
}

pub struct RuleDialogState {
    pub editing_id: Option<String>,
    pub sink_id: String,
    pub categories: BTreeSet<String>,
    pub task_kinds: BTreeSet<String>,
    pub enabled: bool,
    pub saving: bool,
    pub error: Option<String>,
}

impl Default for RuleDialogState {
    fn default() -> Self {
        Self {
            editing_id: None,
            sink_id: String::new(),
            categories: BTreeSet::new(),
            task_kinds: BTreeSet::new(),
            enabled: true,
            saving: false,
            error: None,
        }
    }
}

pub struct PrefDraft {
    pub bools: BTreeMap<&'static str, bool>,
    pub locale: String,
    pub run_mode: u64,
    pub dl_unit: SpeedUnit,
    pub ul_unit: SpeedUnit,
    pub bt_ul_unit: SpeedUnit,
    pub retry_strategy: String,
    pub category_dirs: BTreeMap<String, String>,
    pub routing_rules: Vec<RoutingRuleDraft>,
    pub proxy_scopes: BTreeSet<String>,
    pub doh_provider: String,
    pub tracker_sources: Vec<String>,
    pub last_sync_tracker_time: u64,
    pub bt_encryption_policy: String,
    pub uri_selector: String,
    pub file_allocation: String,
    pub m3u8_format: String,
    pub rpc_host: String,
    pub log_level: String,
    pub log_dir_override: String,
}

impl PrefDraft {
    pub fn flag(&self, key: &str) -> bool {
        self.bools.get(key).copied().unwrap_or(false)
    }

    pub fn set_flag(&mut self, key: &'static str, val: bool) {
        self.bools.insert(key, val);
    }
}

pub fn make_input(
    placeholder: impl Into<String>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<InputState> {
    let ph = placeholder.into();
    cx.new(|cx| InputState::new(window, cx).placeholder(ph))
}

pub fn make_masked_input(
    placeholder: impl Into<String>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<InputState> {
    let ph = placeholder.into();
    cx.new(|cx| InputState::new(window, cx).placeholder(ph).masked(true))
}

pub fn make_textarea(
    placeholder: impl Into<String>,
    rows: usize,
    window: &mut Window,
    cx: &mut App,
) -> Entity<TextareaState> {
    let ph = placeholder.into();
    cx.new(|cx| TextareaState::new(window, cx).placeholder(ph).rows(rows))
}

pub fn make_select(
    items: Vec<Choice<String>>,
    selected: &str,
    window: &mut Window,
    cx: &mut App,
) -> Entity<SelectState<Vec<Choice<String>>>> {
    let idx = items
        .iter()
        .position(|c| c.1 == selected)
        .map(IndexPath::new);
    cx.new(|cx| SelectState::new(items, idx, window, cx))
}

pub fn set_select_items_and_value(
    sel: &Entity<SelectState<Vec<Choice<String>>>>,
    items: Vec<Choice<String>>,
    selected: &str,
    window: &mut Window,
    cx: &mut App,
) {
    sel.update(cx, |s, cx| {
        s.set_items(items, window, cx);
        s.set_selected_value(&selected.to_string(), window, cx);
    });
}

pub fn set_input_value(input: &Entity<InputState>, val: &str, window: &mut Window, cx: &mut App) {
    let owned = val.to_string();
    input.update(cx, |s, cx| s.set_value(owned, window, cx));
}

pub fn set_textarea_value(
    ta: &Entity<TextareaState>,
    val: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let owned = val.to_string();
    ta.update(cx, |s, cx| s.set_value(owned, window, cx));
}

pub fn language_choices() -> Vec<Choice<String>> {
    let mut out = vec![Choice("Auto".to_string(), "auto".to_string())];
    for opt in AVAILABLE_LOCALES {
        out.push(Choice(opt.native_label.to_string(), opt.tag.to_string()));
    }
    out
}

pub fn run_mode_choices(t: &I18n) -> Vec<Choice<String>> {
    vec![
        Choice(t.t("preferences.run-mode-standard"), "1".to_string()),
        Choice(t.t("preferences.run-mode-tray"), "2".to_string()),
    ]
}

pub fn speed_unit_choices() -> Vec<Choice<String>> {
    vec![
        Choice("KB/s".to_string(), "K".to_string()),
        Choice("MB/s".to_string(), "M".to_string()),
    ]
}

pub fn retry_strategy_choices(t: &I18n) -> Vec<Choice<String>> {
    vec![
        Choice(
            t.t("preferences.auto-retry-strategy-static"),
            "static".to_string(),
        ),
        Choice(
            t.t("preferences.auto-retry-strategy-exponential"),
            "exponential".to_string(),
        ),
    ]
}

pub fn font_family_choices(t: &I18n) -> Vec<Choice<String>> {
    vec![
        Choice(t.t("preferences.font-family-system"), "system".to_string()),
        Choice(
            t.t("preferences.font-family-rounded"),
            "rounded".to_string(),
        ),
        Choice(t.t("preferences.font-family-serif"), "serif".to_string()),
        Choice(t.t("preferences.font-family-mono"), "mono".to_string()),
    ]
}

pub fn doh_provider_choices(t: &I18n) -> Vec<Choice<String>> {
    DOH_PROVIDERS
        .iter()
        .map(|(id, _, _)| {
            Choice(
                t.t(&format!("preferences.doh-provider-{id}")),
                (*id).to_string(),
            )
        })
        .collect()
}

pub fn bt_encryption_choices(t: &I18n) -> Vec<Choice<String>> {
    vec![
        Choice(
            t.t("preferences.bt-encryption-plaintext"),
            "plaintext".to_string(),
        ),
        Choice(
            t.t("preferences.bt-encryption-prefer"),
            "prefer".to_string(),
        ),
        Choice(
            t.t("preferences.bt-encryption-require"),
            "require".to_string(),
        ),
    ]
}

pub fn uri_selector_choices(t: &I18n) -> Vec<Choice<String>> {
    vec![
        Choice(
            t.t("preferences.uri-selector-feedback"),
            "feedback".to_string(),
        ),
        Choice(
            t.t("preferences.uri-selector-inorder"),
            "inorder".to_string(),
        ),
        Choice(
            t.t("preferences.uri-selector-adaptive"),
            "adaptive".to_string(),
        ),
    ]
}

pub fn file_allocation_choices(t: &I18n) -> Vec<Choice<String>> {
    vec![
        Choice(
            t.t("preferences.file-allocation-falloc"),
            "falloc".to_string(),
        ),
        Choice(
            t.t("preferences.file-allocation-trunc"),
            "trunc".to_string(),
        ),
        Choice(t.t("preferences.file-allocation-none"), "none".to_string()),
    ]
}

pub fn m3u8_format_choices() -> Vec<Choice<String>> {
    vec![
        Choice(".ts".to_string(), "ts".to_string()),
        Choice(".mp4 (ffmpeg)".to_string(), "mp4".to_string()),
    ]
}

pub fn rpc_host_choices(t: &I18n, stored_host: &str) -> Vec<Choice<String>> {
    let mut out = vec![
        Choice(t.t("preferences.rpc-host-local"), "127.0.0.1".to_string()),
        Choice(t.t("preferences.rpc-host-all"), "0.0.0.0".to_string()),
    ];
    let trimmed = stored_host.trim();
    if !trimmed.is_empty() && trimmed != "127.0.0.1" && trimmed != "0.0.0.0" {
        out.push(Choice(
            t.t_args("preferences.rpc-host-custom", &[("host", trimmed)]),
            trimmed.to_string(),
        ));
    }
    out
}

pub fn log_level_choices() -> Vec<Choice<String>> {
    ["error", "warn", "info", "debug"]
        .into_iter()
        .map(|lvl| Choice(lvl.to_string(), lvl.to_string()))
        .collect()
}

pub fn usenet_cleanup_choices(t: &I18n) -> Vec<Choice<String>> {
    vec![
        Choice(
            t.t("preferences.usenet-cleanup-keep"),
            "keep-all".to_string(),
        ),
        Choice(
            t.t("preferences.usenet-cleanup-par2"),
            "delete-par2".to_string(),
        ),
    ]
}

pub fn usenet_security_choices(t: &I18n) -> Vec<Choice<String>> {
    vec![
        Choice(t.t("preferences.usenet-tls"), "implicit-tls".to_string()),
        Choice(t.t("preferences.usenet-starttls"), "starttls".to_string()),
        Choice(t.t("preferences.usenet-plain"), "plain".to_string()),
    ]
}

pub fn usenet_auth_choices(t: &I18n) -> Vec<Choice<String>> {
    vec![
        Choice(
            t.t("preferences.usenet-auth-credentials"),
            "credentials".to_string(),
        ),
        Choice(
            t.t("preferences.usenet-auth-anonymous"),
            "anonymous".to_string(),
        ),
    ]
}

pub fn sink_protocol_choices() -> Vec<Choice<String>> {
    vec![
        Choice("WebDAV".to_string(), "webdav".to_string()),
        Choice("S3".to_string(), "s3".to_string()),
        Choice("SFTP".to_string(), "sftp".to_string()),
        Choice("FTP / FTPS".to_string(), "ftp".to_string()),
    ]
}

pub fn post_action_choices(t: &I18n) -> Vec<Choice<String>> {
    vec![
        Choice(t.t("cloudSinks.postKeep"), "keep".to_string()),
        Choice(t.t("cloudSinks.postTrash"), "trash".to_string()),
        Choice(t.t("cloudSinks.postMove"), "move".to_string()),
    ]
}

pub fn build_draft_from_config(cfg: &Value, window: &mut Window, cx: &mut App) -> PrefDraft {
    let bools = extract_draft_bools(cfg);
    let (category_dirs, routing_rules) = extract_dirs_and_rules(cfg, window, cx);
    let proxy_scopes = extract_proxy_scopes(cfg);
    let (_, dl_unit) = split_speed_limit(cfg.get("max-overall-download-limit"));
    let (_, ul_unit) = split_speed_limit(cfg.get("max-overall-upload-limit"));
    let (_, bt_ul_unit) = split_speed_limit(cfg.get("bt-upload-rate-limit"));
    let stored_doh_provider = cfg_str(cfg, "doh-provider", "cloudflare");
    let stored_doh_url = cfg_str(cfg, "doh-url", "");
    let raw_log_level = cfg_str(cfg, "log-level", "warn");
    let log_level = match raw_log_level.as_str() {
        "verbose" | "silly" | "trace" => "debug".to_string(),
        "error" | "warn" | "info" | "debug" => raw_log_level,
        _ => "warn".to_string(),
    };

    PrefDraft {
        bools,
        locale: cfg_str(cfg, "locale", "auto"),
        run_mode: cfg_u64(cfg, "run-mode", 1).clamp(1, 2),
        dl_unit,
        ul_unit,
        bt_ul_unit,
        retry_strategy: cfg_str(cfg, "auto-retry-strategy", "static"),
        category_dirs,
        routing_rules,
        proxy_scopes,
        doh_provider: resolve_doh_provider(&stored_doh_provider, &stored_doh_url).to_string(),
        tracker_sources: cfg_str_list(cfg, "tracker-source"),
        last_sync_tracker_time: cfg_u64(cfg, "last-sync-tracker-time", 0),
        bt_encryption_policy: cfg_str(cfg, "bt-encryption-policy", "prefer"),
        uri_selector: cfg_str(cfg, "uri-selector", "feedback"),
        file_allocation: cfg_str(cfg, "file-allocation", "falloc"),
        m3u8_format: cfg_str(cfg, "m3u8-output-format", "ts"),
        rpc_host: {
            let h = cfg_str(cfg, "rpc-host", "127.0.0.1");
            if h.trim().is_empty() {
                "127.0.0.1".to_string()
            } else {
                h
            }
        },
        log_level,
        log_dir_override: cfg_str(cfg, "log-dir-override", ""),
    }
}

fn extract_draft_bools(cfg: &Value) -> BTreeMap<&'static str, bool> {
    let mut bools = BTreeMap::new();
    let specs: &[(&'static str, bool)] = &[
        ("open-at-login", false),
        ("resume-all-when-app-launched", false),
        ("purge-record-on-start", false),
        ("bt-save-metadata", true),
        ("bt-force-encryption", false),
        ("enable-seeding", false),
        ("keep-seeding", false),
        ("auto-retry", false),
        ("auto-detect-low-speed-tasks", false),
        ("new-task-show-downloading", true),
        ("task-notification", true),
        ("clipboard-watch", true),
        ("prevent-sleep-while-downloading", true),
        ("shutdown-when-complete", false),
        ("no-confirm-before-delete-task", false),
        ("auto-file-renaming", true),
        ("completion-script-enabled", false),
        ("doh-enable", false),
        ("doh-fallback", true),
        ("auto-sync-tracker", true),
        ("bt-ban-corrupt-peers", true),
        ("bt-enable-upnp", true),
        ("bt-enable-lsd", true),
        ("bt-create-subfolder", true),
        ("bt-listen-v6", false),
        ("send-auth-to-all-mirrors", false),
        ("ed2k-enable-kad", true),
        ("ed2k-enable-upload", true),
        ("slsk-enable", false),
        ("slsk-share-enable", false),
        ("slsk-file-in-parent-folder", false),
        ("auto-check-update", false),
        ("rpc-allow-origin-all", false),
        ("rpc-allow-any-dir", false),
        ("pbh-enable", false),
        ("no-netrc", false),
    ];
    for &(key, default) in specs {
        bools.insert(key, cfg_bool(cfg, key, default));
    }
    let use_remote_time = cfg
        .get("use-remote-file-time")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| cfg_bool(cfg, "remote-time", false));
    bools.insert("use-remote-file-time", use_remote_time);
    bools.insert(
        "http-proxy-enable",
        proxy_bool(cfg, &["http", "enable"], Some("enable-proxy")),
    );
    bools.insert(
        "p2p-proxy-enable",
        proxy_bool(cfg, &["p2p", "enable"], None),
    );
    bools
}

fn extract_dirs_and_rules(
    cfg: &Value,
    window: &mut Window,
    cx: &mut App,
) -> (BTreeMap<String, String>, Vec<RoutingRuleDraft>) {
    let mut category_dirs = BTreeMap::new();
    if let Some(obj) = cfg.get("file-category-dirs").and_then(Value::as_object) {
        for cat in FILE_CATEGORIES {
            if let Some(v) = obj.get(cat).and_then(Value::as_str) {
                if !v.trim().is_empty() {
                    category_dirs.insert(cat.to_string(), v.to_string());
                }
            }
        }
    }
    let mut routing_rules: Vec<RoutingRuleDraft> = Vec::new();
    if let Some(arr) = cfg.get("task-routing-rules").and_then(Value::as_array) {
        for item in arr {
            let id = item.get("id").and_then(Value::as_str).unwrap_or("");
            let usable = !id.is_empty() && routing_rules.iter().all(|rule| rule.id != id);
            let pat = item.get("pattern").and_then(Value::as_str).unwrap_or("");
            let lbl = item.get("label").and_then(Value::as_str).unwrap_or("");
            let dir = item.get("dir").and_then(Value::as_str).unwrap_or("");
            let en = item.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            let p_in = make_input("*.iso", window, cx);
            set_input_value(&p_in, pat, window, cx);
            let l_in = make_input("", window, cx);
            set_input_value(&l_in, lbl, window, cx);
            let d_in = make_input("", window, cx);
            set_input_value(&d_in, dir, window, cx);
            routing_rules.push(RoutingRuleDraft {
                id: if usable {
                    id.to_string()
                } else {
                    new_uuid_v4()
                },
                pattern: p_in,
                label: l_in,
                dir: d_in,
                enabled: en,
            });
        }
    }
    (category_dirs, routing_rules)
}

fn extract_proxy_scopes(cfg: &Value) -> BTreeSet<String> {
    let mut proxy_scopes = BTreeSet::new();
    if let Some(arr) = cfg
        .get("proxy")
        .and_then(|p| p.get("http"))
        .and_then(|h| h.get("scope"))
        .and_then(Value::as_array)
    {
        for s in arr.iter().filter_map(Value::as_str) {
            proxy_scopes.insert(s.to_string());
        }
    } else {
        for s in PROXY_SCOPES {
            proxy_scopes.insert(s.to_string());
        }
    }
    proxy_scopes
}

pub fn create_basic_inputs(t: &I18n, window: &mut Window, cx: &mut App) -> BasicInputs {
    BasicInputs {
        dir: make_input("", window, cx),
        dl_limit: make_input("0", window, cx),
        ul_limit: make_input("0", window, cx),
        bt_ul_limit: make_input("0", window, cx),
        seed_ratio: make_input(DEFAULT_SEED_RATIO.to_string(), window, cx),
        seed_time: make_input("0", window, cx),
        max_concurrent: make_input("5", window, cx),
        split: make_input("16", window, cx),
        retry_interval: make_input("5", window, cx),
        retry_max_attempts: make_input("5", window, cx),
        worker_max_retries: make_input("5", window, cx),
        low_speed_threshold: make_input("20", window, cx),
        clipboard_extensions: make_textarea(
            t.t("preferences.clipboard-watch-ext-placeholder"),
            3,
            window,
            cx,
        ),
    }
}

pub fn create_advanced_inputs(t: &I18n, window: &mut Window, cx: &mut App) -> AdvancedInputs {
    AdvancedInputs {
        script_cmd: make_input(
            t.t("preferences.completion-script-command-placeholder"),
            window,
            cx,
        ),
        script_args: make_input(
            t.t("preferences.completion-script-args-placeholder"),
            window,
            cx,
        ),
        script_timeout: make_input("30000", window, cx),
        http_proxy_server: make_input(t.t("task.task-proxy-placeholder"), window, cx),
        http_proxy_bypass: make_textarea(t.t("preferences.proxy-bypass-input-tips"), 2, window, cx),
        p2p_tcp_server: make_input(t.t("task.task-proxy-placeholder"), window, cx),
        p2p_tcp_bypass: make_textarea(t.t("preferences.proxy-bypass-input-tips"), 2, window, cx),
        p2p_udp_server: make_input(
            t.t("preferences.proxy-p2p-udp-server-placeholder"),
            window,
            cx,
        ),
        p2p_udp_bypass: make_textarea(t.t("preferences.proxy-bypass-input-tips"), 2, window, cx),
        doh_url: make_input(t.t("preferences.doh-url-placeholder"), window, cx),
        doh_bootstrap: make_input(t.t("preferences.doh-bootstrap-placeholder"), window, cx),
        bt_tracker: make_textarea(t.t("preferences.bt-tracker-input-tips"), 3, window, cx),
        bt_max_peers: make_input("100", window, cx),
        bt_max_outstanding: make_input("0", window, cx),
        bt_max_connections: make_input("400", window, cx),
        bt_ban_strikes: make_input("3", window, cx),
        bt_upnp_lease: make_input("300", window, cx),
        connect_timeout: make_input("60", window, cx),
        nzb_body_timeout: make_input("30", window, cx),
        lowest_speed_limit: make_input("0", window, cx),
        lowest_speed_timeout: make_input("30", window, cx),
        ed2k_server: make_textarea(t.t("preferences.ed2k-server-input-tips"), 3, window, cx),
        ed2k_kad_port: make_input("4672", window, cx),
        slsk_username: make_input("", window, cx),
        slsk_password: make_masked_input("", window, cx),
        slsk_server: make_input("server.slsknet.org:2242", window, cx),
        slsk_port: make_input("2234", window, cx),
        slsk_slots: make_input("2", window, cx),
        slsk_queue: make_input("50", window, cx),
        slsk_dir: make_input(t.t("preferences.slsk-download-dir-input-tips"), window, cx),
        slsk_share_dirs: make_textarea(
            t.t("preferences.slsk-share-dirs-input-tips"),
            3,
            window,
            cx,
        ),
        ftp_user: make_input("anonymous", window, cx),
        ftp_passwd: make_masked_input("risuko@", window, cx),
        sftp_private_key: make_input("~/.ssh/id_rsa", window, cx),
        sftp_passphrase: make_masked_input(t.t("preferences.sftp-key-passphrase-tips"), window, cx),
        media_format: make_input(t.t("preferences.media-format-placeholder"), window, cx),
        rpc_port: make_input("16800", window, cx),
        rpc_secret: make_masked_input("RPC Secret", window, cx),
        pbh_port: make_input("16801", window, cx),
        pbh_secret: make_masked_input("RPC Token", window, cx),
        bt_port: make_input("21301", window, cx),
        dht_port: make_input("26701", window, cx),
        ed2k_port: make_input("4662", window, cx),
        user_agent: make_textarea("User-Agent", 2, window, cx),
        load_cookies: make_input(t.t("preferences.load-cookies-placeholder"), window, cx),
        netrc_path: make_input(t.t("preferences.netrc-path-placeholder"), window, cx),
        engine_overrides: make_textarea(
            t.t("preferences.engine-overrides-placeholder"),
            6,
            window,
            cx,
        ),
        sync_server: make_input(t.t("sync.cloud-sync-server-url-placeholder"), window, cx),
    }
}

pub fn create_usenet_dialog_inputs(
    t: &I18n,
    window: &mut Window,
    cx: &mut App,
) -> UsenetDialogInputs {
    UsenetDialogInputs {
        name: make_input(
            t.t("preferences.usenet-profile-name-placeholder"),
            window,
            cx,
        ),
        host: make_input("news.example.com", window, cx),
        port: make_input("563", window, cx),
        username: make_input("", window, cx),
        password: make_masked_input("", window, cx),
        priority: make_input("0", window, cx),
        max_connections: make_input("4", window, cx),
        security_select: make_select(usenet_security_choices(t), "implicit-tls", window, cx),
        auth_select: make_select(usenet_auth_choices(t), "credentials", window, cx),
        limit_max_entries: make_input("500000", window, cx),
        limit_max_expanded: make_input("2048", window, cx),
        limit_max_entry: make_input("512", window, cx),
        limit_max_ratio: make_input("1000", window, cx),
        limit_free_reserve: make_input("10", window, cx),
        limit_max_hours: make_input("6", window, cx),
    }
}

pub fn create_sink_dialog_inputs(t: &I18n, window: &mut Window, cx: &mut App) -> SinkDialogInputs {
    SinkDialogInputs {
        label: make_input(t.t("cloudSinks.labelPlaceholder"), window, cx),
        protocol_select: make_select(sink_protocol_choices(), "webdav", window, cx),
        saved_login_select: make_select(
            vec![Choice(t.t("cloudSinks.savedLoginNone"), "none".to_string())],
            "none",
            window,
            cx,
        ),
        webdav_endpoint: make_input("https://dav.example.com", window, cx),
        webdav_base_path: make_input("/risuko", window, cx),
        webdav_user: make_input("", window, cx),
        webdav_pass: make_masked_input("", window, cx),
        s3_endpoint: make_input(t.t("cloudSinks.s3EndpointPlaceholder"), window, cx),
        s3_region: make_input(t.t("cloudSinks.s3RegionPlaceholder"), window, cx),
        s3_bucket: make_input("", window, cx),
        s3_access_key: make_input("", window, cx),
        s3_secret_key: make_masked_input("", window, cx),
        s3_prefix: make_input("uploads/", window, cx),
        sftp_host: make_input("sftp.example.com", window, cx),
        sftp_port: make_input("22", window, cx),
        sftp_user: make_input("", window, cx),
        sftp_pass: make_masked_input("", window, cx),
        sftp_base_path: make_input(t.t("cloudSinks.sftpBasePathPlaceholder"), window, cx),
        sftp_private_key: make_textarea("-----BEGIN OPENSSH PRIVATE KEY-----", 3, window, cx),
        ftp_host: make_input("ftp.example.com", window, cx),
        ftp_port: make_input("21", window, cx),
        ftp_user: make_input("", window, cx),
        ftp_pass: make_masked_input("", window, cx),
        ftp_base_path: make_input("/uploads", window, cx),
        post_action_select: make_select(post_action_choices(t), "keep", window, cx),
        move_target: make_input(t.t("cloudSinks.moveTargetPlaceholder"), window, cx),
    }
}

pub fn create_rule_dialog_inputs(t: &I18n, window: &mut Window, cx: &mut App) -> RuleDialogInputs {
    RuleDialogInputs {
        label: make_input(t.t("cloudSinks.ruleLabelPlaceholder"), window, cx),
        sink_select: make_select(Vec::new(), "", window, cx),
        extensions: make_input("mp4, mkv, iso", window, cx),
        min_size_mb: make_input(t.t("cloudSinks.ruleAnySize"), window, cx),
        max_size_mb: make_input(t.t("cloudSinks.ruleAnySize"), window, cx),
    }
}

pub fn sync_basic_inputs_from_config(
    inputs: &BasicInputs,
    cfg: &Value,
    window: &mut Window,
    cx: &mut App,
) {
    let (dl_val, _) = split_speed_limit(cfg.get("max-overall-download-limit"));
    let (ul_val, _) = split_speed_limit(cfg.get("max-overall-upload-limit"));
    let (bt_ul_val, _) = split_speed_limit(cfg.get("bt-upload-rate-limit"));
    set_input_value(&inputs.dir, &cfg_str(cfg, "dir", ""), window, cx);
    set_input_value(&inputs.dl_limit, &dl_val.to_string(), window, cx);
    set_input_value(&inputs.ul_limit, &ul_val.to_string(), window, cx);
    set_input_value(&inputs.bt_ul_limit, &bt_ul_val.to_string(), window, cx);
    set_input_value(
        &inputs.seed_ratio,
        &cfg_str(cfg, "seed-ratio", &DEFAULT_SEED_RATIO.to_string()),
        window,
        cx,
    );
    set_input_value(
        &inputs.seed_time,
        &cfg_str(cfg, "seed-time", "0"),
        window,
        cx,
    );
    set_input_value(
        &inputs.max_concurrent,
        &cfg_u64(cfg, "max-concurrent-downloads", 5).to_string(),
        window,
        cx,
    );
    set_input_value(
        &inputs.split,
        &cfg_u64(cfg, "split", 16).to_string(),
        window,
        cx,
    );
    set_input_value(
        &inputs.retry_interval,
        &cfg_u64(cfg, "auto-retry-interval", 5).to_string(),
        window,
        cx,
    );
    set_input_value(
        &inputs.retry_max_attempts,
        &cfg_u64(cfg, "auto-retry-max-attempts", 5).to_string(),
        window,
        cx,
    );
    set_input_value(
        &inputs.worker_max_retries,
        &cfg_u64(cfg, "max-worker-retries", 5).to_string(),
        window,
        cx,
    );
    set_input_value(
        &inputs.low_speed_threshold,
        &cfg_u64(cfg, "low-speed-threshold", 20).to_string(),
        window,
        cx,
    );
    let exts = cfg_str_list(cfg, "clipboard-watch-extensions");
    let ext_text = if exts.is_empty() && cfg.get("clipboard-watch-extensions").is_none() {
        DEFAULT_CLIPBOARD_EXTENSIONS.join(", ")
    } else {
        exts.join(", ")
    };
    set_textarea_value(&inputs.clipboard_extensions, &ext_text, window, cx);
}

pub fn sync_advanced_inputs_from_config(
    inputs: &AdvancedInputs,
    cfg: &Value,
    window: &mut Window,
    cx: &mut App,
) {
    set_input_value(
        &inputs.script_cmd,
        &cfg_str(cfg, "completion-script-command", ""),
        window,
        cx,
    );
    set_input_value(
        &inputs.script_args,
        &cfg_str(cfg, "completion-script-args", ""),
        window,
        cx,
    );
    set_input_value(
        &inputs.script_timeout,
        &cfg_u64(cfg, "completion-script-timeout-ms", 30000).to_string(),
        window,
        cx,
    );
    set_input_value(
        &inputs.http_proxy_server,
        &proxy_str(cfg, &["http", "server"], Some("all-proxy")),
        window,
        cx,
    );
    set_textarea_value(
        &inputs.http_proxy_bypass,
        &proxy_str(cfg, &["http", "bypass"], Some("no-proxy")),
        window,
        cx,
    );
    set_input_value(
        &inputs.p2p_tcp_server,
        &proxy_str(cfg, &["p2p", "server"], Some("p2p-proxy")),
        window,
        cx,
    );
    set_textarea_value(
        &inputs.p2p_tcp_bypass,
        &proxy_str(cfg, &["p2p", "bypass"], Some("p2p-no-proxy")),
        window,
        cx,
    );
    set_input_value(
        &inputs.p2p_udp_server,
        &proxy_str(cfg, &["p2p", "udp", "server"], Some("p2p-udp-proxy")),
        window,
        cx,
    );
    set_textarea_value(
        &inputs.p2p_udp_bypass,
        &proxy_str(cfg, &["p2p", "udp", "bypass"], Some("p2p-udp-no-proxy")),
        window,
        cx,
    );
    set_input_value(&inputs.doh_url, &cfg_str(cfg, "doh-url", ""), window, cx);
    set_input_value(
        &inputs.doh_bootstrap,
        &cfg_str(cfg, "doh-bootstrap", ""),
        window,
        cx,
    );
    set_textarea_value(
        &inputs.bt_tracker,
        &comma_to_lines(&cfg_str(cfg, "bt-tracker", "")),
        window,
        cx,
    );
    set_input_value(
        &inputs.bt_max_peers,
        &cfg_u64(cfg, "bt-max-peers-per-torrent", 100).to_string(),
        window,
        cx,
    );
    set_input_value(
        &inputs.bt_max_outstanding,
        &cfg_u64(cfg, "bt-max-outstanding-per-peer", 0).to_string(),
        window,
        cx,
    );
    set_input_value(
        &inputs.bt_max_connections,
        &cfg_u64(cfg, "bt-max-connections", 400).to_string(),
        window,
        cx,
    );
    set_input_value(
        &inputs.bt_ban_strikes,
        &cfg_u64(cfg, "bt-ban-corrupt-strikes", 3).to_string(),
        window,
        cx,
    );
    set_input_value(
        &inputs.bt_upnp_lease,
        &cfg_u64(cfg, "bt-upnp-lease", 300).to_string(),
        window,
        cx,
    );
    sync_advanced_inputs_network_and_dev(inputs, cfg, window, cx);
}

fn sync_slsk_inputs(inputs: &AdvancedInputs, cfg: &Value, window: &mut Window, cx: &mut App) {
    set_input_value(
        &inputs.slsk_username,
        &cfg_str(cfg, "slsk-username", ""),
        window,
        cx,
    );
    set_input_value(&inputs.slsk_password, "", window, cx);
    set_input_value(
        &inputs.slsk_server,
        &cfg_str(cfg, "slsk-server", "server.slsknet.org:2242"),
        window,
        cx,
    );
    set_input_value(
        &inputs.slsk_port,
        &cfg_u64(cfg, "slsk-listen-port", 2234).to_string(),
        window,
        cx,
    );
    set_input_value(
        &inputs.slsk_slots,
        &cfg_u64(cfg, "slsk-upload-slots", 2).to_string(),
        window,
        cx,
    );
    set_input_value(
        &inputs.slsk_queue,
        &cfg_u64(cfg, "slsk-max-queued-per-user", 50).to_string(),
        window,
        cx,
    );
    set_input_value(
        &inputs.slsk_dir,
        &cfg_str(cfg, "slsk-download-dir", ""),
        window,
        cx,
    );
    // The engine also accepts one folder per line in a single string
    let share_dirs = match cfg.get("slsk-share-dirs") {
        Some(Value::String(lines)) => lines.clone(),
        Some(Value::Array(dirs)) => dirs
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n"),
        Some(Value::Null | Value::Bool(_) | Value::Number(_) | Value::Object(_)) | None => {
            String::new()
        }
    };
    set_textarea_value(&inputs.slsk_share_dirs, &share_dirs, window, cx);
}

fn sync_advanced_inputs_network_and_dev(
    inputs: &AdvancedInputs,
    cfg: &Value,
    window: &mut Window,
    cx: &mut App,
) {
    set_input_value(
        &inputs.connect_timeout,
        &cfg_u64(cfg, "connect-timeout", 60).to_string(),
        window,
        cx,
    );
    set_input_value(
        &inputs.nzb_body_timeout,
        &cfg_u64(cfg, "nzb-body-timeout", 30).to_string(),
        window,
        cx,
    );
    let low_kib = cfg_u64(cfg, "lowest-speed-limit", 0) / 1024;
    set_input_value(&inputs.lowest_speed_limit, &low_kib.to_string(), window, cx);
    set_input_value(
        &inputs.lowest_speed_timeout,
        &cfg_u64(cfg, "lowest-speed-limit-timeout", 30).to_string(),
        window,
        cx,
    );
    let raw_ed2k = cfg_str(cfg, "ed2k-server", DEFAULT_ED2K_SERVERS);
    set_textarea_value(
        &inputs.ed2k_server,
        &comma_to_lines(if raw_ed2k.trim().is_empty() {
            DEFAULT_ED2K_SERVERS
        } else {
            &raw_ed2k
        }),
        window,
        cx,
    );
    set_input_value(
        &inputs.ed2k_kad_port,
        &cfg_u64(cfg, "ed2k-kad-port", 4672).to_string(),
        window,
        cx,
    );
    sync_slsk_inputs(inputs, cfg, window, cx);
    set_input_value(&inputs.ftp_user, &cfg_str(cfg, "ftp-user", ""), window, cx);
    set_input_value(
        &inputs.ftp_passwd,
        &cfg_str(cfg, "ftp-passwd", ""),
        window,
        cx,
    );
    set_input_value(
        &inputs.sftp_private_key,
        &cfg_str(cfg, "sftp-private-key", ""),
        window,
        cx,
    );
    set_input_value(
        &inputs.sftp_passphrase,
        &cfg_str(cfg, "sftp-private-key-passphrase", ""),
        window,
        cx,
    );
    let media_fmt = {
        let m = cfg_str(cfg, "media-format", "");
        if m.is_empty() {
            cfg_str(cfg, "youtube-format", "")
        } else {
            m
        }
    };
    set_input_value(&inputs.media_format, &media_fmt, window, cx);
    sync_advanced_inputs_rpc_ports_and_dev(inputs, cfg, window, cx);
}

fn sync_advanced_inputs_rpc_ports_and_dev(
    inputs: &AdvancedInputs,
    cfg: &Value,
    window: &mut Window,
    cx: &mut App,
) {
    set_input_value(
        &inputs.rpc_port,
        &cfg_str(cfg, "rpc-listen-port", "16800"),
        window,
        cx,
    );
    set_input_value(
        &inputs.rpc_secret,
        &cfg_str(cfg, "rpc-secret", ""),
        window,
        cx,
    );
    set_input_value(
        &inputs.pbh_port,
        &cfg_str(cfg, "pbh-listen-port", "16801"),
        window,
        cx,
    );
    set_input_value(
        &inputs.pbh_secret,
        &cfg_str(cfg, "pbh-rpc-secret", ""),
        window,
        cx,
    );
    set_input_value(
        &inputs.bt_port,
        &cfg_str(cfg, "listen-port", "21301"),
        window,
        cx,
    );
    set_input_value(
        &inputs.dht_port,
        &cfg_str(cfg, "dht-listen-port", "26701"),
        window,
        cx,
    );
    set_input_value(
        &inputs.ed2k_port,
        &cfg_str(cfg, "ed2k-port", "4662"),
        window,
        cx,
    );
    set_textarea_value(
        &inputs.user_agent,
        &cfg_str(cfg, "user-agent", ""),
        window,
        cx,
    );
    set_input_value(
        &inputs.load_cookies,
        &cfg_str(cfg, "load-cookies", ""),
        window,
        cx,
    );
    set_input_value(
        &inputs.netrc_path,
        &cfg_str(cfg, "netrc-path", ""),
        window,
        cx,
    );
    let overrides_val = cfg
        .get("engine-overrides")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let overrides_str =
        serde_json::to_string_pretty(&overrides_val).unwrap_or_else(|_| "{}".into());
    set_textarea_value(&inputs.engine_overrides, &overrides_str, window, cx);
    let sync_url =
        normalize_sync_server_url(cfg.get("cloud-sync-server-url").and_then(Value::as_str));
    set_input_value(&inputs.sync_server, &sync_url, window, cx);
}

pub fn read_usenet_archive_limits(cfg: &Value) -> UsenetArchiveLimits {
    let defaults = default_usenet_archive_limits();
    cfg.get("usenet-archive-limits")
        .and_then(|v| serde_json::from_value::<UsenetArchiveLimits>(v.clone()).ok())
        .unwrap_or(defaults)
}

pub fn sync_usenet_limit_inputs(
    inputs: &UsenetDialogInputs,
    cfg: &Value,
    window: &mut Window,
    cx: &mut App,
) {
    let limits = read_usenet_archive_limits(cfg);
    set_input_value(
        &inputs.limit_max_entries,
        &limits.max_entries.to_string(),
        window,
        cx,
    );
    let exp_gib = (limits.max_expanded_bytes as f64 / GIB as f64).round() as u64;
    let ent_gib = (limits.max_entry_bytes as f64 / GIB as f64).round() as u64;
    let res_gib = (limits.free_space_reserve_bytes as f64 / GIB as f64).round() as u64;
    let hours = ((limits.max_active_seconds as f64 / 3600.0) * 100.0).round() / 100.0;
    set_input_value(
        &inputs.limit_max_expanded,
        &exp_gib.max(1).to_string(),
        window,
        cx,
    );
    set_input_value(
        &inputs.limit_max_entry,
        &ent_gib.max(1).to_string(),
        window,
        cx,
    );
    set_input_value(
        &inputs.limit_max_ratio,
        &limits.max_compression_ratio.to_string(),
        window,
        cx,
    );
    set_input_value(
        &inputs.limit_free_reserve,
        &res_gib.max(1).to_string(),
        window,
        cx,
    );
    set_input_value(&inputs.limit_max_hours, &format!("{hours}"), window, cx);
}
