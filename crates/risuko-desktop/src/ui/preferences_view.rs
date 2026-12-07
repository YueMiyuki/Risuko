use crate::ui::toast::Tone;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputContentType, InputEvent, InputState, TextareaState};
use gpui_kit::component::select::{Select, SelectState};
use gpui_kit::component::{h_flex, v_flex, Icon, IndexPath, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    canvas, div, px, rgb, App, AppContext as _, Context, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window,
};
use risuko_core::engine::upload::{
    FtpConfig, PostUploadAction, S3Config, SftpConfig, SinkConfig, UploadRule, UploadSinkRecord,
    WebdavConfig,
};
use risuko_core::engine::usenet::UsenetProviderProfile;
use risuko_core::i18n::{I18n, AVAILABLE_LOCALES};
use risuko_core::preferences::{DOH_PROVIDERS, TRACKER_SOURCE_OPTIONS};
use risuko_core::search_index::{PreferenceSearchEntry, PreferenceTab};
use risuko_core::utils::format::build_rpc_url;
use risuko_core::utils::speed_limit::EngineMode;
use risuko_core::RisukoCore;
use serde_json::{json, Map, Value};

use crate::shell::os_services;
use crate::shell::protocol_handlers::{self, DefaultProtocolClients};

use super::motion::{
    glide_pill, inline_presence, mo_enter, page_swap, segmented_pill_overlay, spinning_icon,
    EnterPreset,
};
use super::theme::{apply_risuko_theme, font_family_for_pref, font_size_for_pref, RisukoPalette};
use super::{
    control_input, control_textarea, copy_to_clipboard, prompt_directory, run_on_core,
    search_input, BoxUiAction, Choice,
};

const SYNC_CATEGORY_IDS: &[&str] = &[
    "appearance",
    "language",
    "network",
    "tracker",
    "directories",
    "download",
    "media",
    "stats",
    "task-routing",
    "notifications",
    "low-speed",
    "system",
    "engine",
    "dns",
    "logs",
    "bittorrent",
    "ports",
    "ftp",
    "usenet",
    "g2-gnutella",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefTab {
    Basic,
    Appearance,
    Advanced,
    Usenet,
    CloudSinks,
    Sync,
}

impl PrefTab {
    pub fn from_name(name: &str) -> Self {
        let lower = name.trim().to_ascii_lowercase();
        match lower.as_str() {
            "appearance" | "theme" | "typography" | "list" | "window" => Self::Appearance,
            "advanced" | "proxy" | "doh" | "trackers" | "ed2k" | "ftp" | "rpc" | "ports"
            | "protocols" | "http" | "script" | "developer" | "rpc-listen-port"
            | "rpc-allow-any-dir" => Self::Advanced,
            "usenet" => Self::Usenet,
            "cloud-sinks" | "cloudsinks" | "sinks" => Self::CloudSinks,
            "sync" | "cloud-sync" | "cloudsync" => Self::Sync,
            s if s.starts_with("rpc-")
                || s.starts_with("pbh-")
                || s.starts_with("proxy")
                || s.starts_with("doh")
                || s.starts_with("completion-script") =>
            {
                Self::Advanced
            }
            _ => Self::Basic,
        }
    }

    fn from_search_tab(tab: PreferenceTab) -> Self {
        match tab {
            PreferenceTab::Basic => Self::Basic,
            PreferenceTab::Appearance => Self::Appearance,
            PreferenceTab::Advanced => Self::Advanced,
            PreferenceTab::Usenet => Self::Usenet,
            PreferenceTab::CloudSinks => Self::CloudSinks,
            PreferenceTab::Sync => Self::Sync,
        }
    }

    fn label_key(self) -> &'static str {
        match self {
            Self::Basic => "preferences.basic",
            Self::Appearance => "preferences.appearance",
            Self::Advanced => "preferences.advanced",
            Self::Usenet => "preferences.usenet",
            Self::CloudSinks => "preferences.cloudSinks",
            Self::Sync => "subnav.sync",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Basic => 0,
            Self::Appearance => 1,
            Self::Advanced => 2,
            Self::Usenet => 3,
            Self::CloudSinks => 4,
            Self::Sync => 5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SinkKindChoice {
    Webdav,
    S3,
    Sftp,
    Ftp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrefConfirmAction {
    ResetSession,
    FactoryReset,
}

struct CookieBrowser {
    id: String,
    name: String,
}

#[derive(Default)]
struct PrefTabBounds {
    strip_origin: (f32, f32),
    tabs: [(f32, f32, f32); 6],
    placed: (f32, f32),
}

pub struct PreferencesView {
    core: Arc<RisukoCore>,
    tab: PrefTab,
    tab_bounds: Rc<RefCell<PrefTabBounds>>,
    config: Value,
    search_input: Entity<InputState>,
    dir_input: Entity<InputState>,
    proxy_input: Entity<InputState>,
    no_proxy_input: Entity<TextareaState>,
    p2p_proxy_input: Entity<InputState>,
    p2p_no_proxy_input: Entity<TextareaState>,
    doh_url_input: Entity<InputState>,
    bt_tracker_input: Entity<TextareaState>,
    rpc_host: Entity<SelectState<Vec<Choice<String>>>>,
    rpc_port_input: Entity<InputState>,
    rpc_secret_input: Entity<InputState>,
    pbh_port_input: Entity<InputState>,
    pbh_secret_input: Entity<InputState>,
    dl_limit_input: Entity<InputState>,
    ul_limit_input: Entity<InputState>,
    max_concurrent_input: Entity<InputState>,
    split_input: Entity<InputState>,
    bt_port_input: Entity<InputState>,
    dht_port_input: Entity<InputState>,
    ed2k_port_input: Entity<InputState>,
    seed_ratio_input: Entity<InputState>,
    seed_time_input: Entity<InputState>,
    ua_input: Entity<TextareaState>,
    cookie_url_input: Entity<InputState>,
    sync_server_input: Entity<InputState>,
    script_cmd_input: Entity<InputState>,
    script_args_input: Entity<InputState>,
    show_usenet_form: bool,
    usenet_name_input: Entity<InputState>,
    usenet_host_input: Entity<InputState>,
    usenet_port_input: Entity<InputState>,
    usenet_user_input: Entity<InputState>,
    usenet_pass_input: Entity<InputState>,
    usenet_security: String,
    show_sink_form: bool,
    sink_kind: SinkKindChoice,
    sink_label_input: Entity<InputState>,
    sink_endpoint_input: Entity<InputState>,
    sink_bucket_input: Entity<InputState>,
    sink_user_input: Entity<InputState>,
    sink_pass_input: Entity<InputState>,
    autostart_enabled: bool,
    protocols: DefaultProtocolClients,
    cookie_browsers: Vec<CookieBrowser>,
    upload_sinks: Vec<UploadSinkRecord>,
    default_sink_id: Option<String>,
    upload_rules: Vec<UploadRule>,
    upload_jobs_count: usize,
    confirm_action: Option<PrefConfirmAction>,

    busy: bool,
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
        let mk = |ph: &str, key: &str, window: &mut Window, cx: &mut Context<Self>| {
            let val = config
                .get(key)
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => String::new(),
                })
                .unwrap_or_default();
            let ph_owned = ph.to_string();
            cx.new(move |cx| {
                let mut s = InputState::new(window, cx).placeholder(ph_owned);
                if !val.is_empty() {
                    s.set_value(val, window, cx);
                }
                s
            })
        };

        let mk_val = |ph: &str, val: String, window: &mut Window, cx: &mut Context<Self>| {
            let ph_owned = ph.to_string();
            cx.new(move |cx| {
                let mut s = InputState::new(window, cx).placeholder(ph_owned);
                if !val.is_empty() {
                    s.set_value(val, window, cx);
                }
                s
            })
        };
        let norm_proxy = risuko_engine::config::normalize_proxy_config(
            config.get("proxy").unwrap_or(&Value::Null),
        );
        let profiles = risuko_engine::config::proxy_profiles(&norm_proxy);
        let http_prof = profiles.http.unwrap_or_default();
        let p2p_prof = profiles.p2p.unwrap_or_default();
        let init_http_server = if http_prof.server.is_empty() {
            config
                .get("all-proxy")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        } else {
            http_prof.server
        };
        let init_http_bypass = if http_prof.bypass.is_empty() {
            config
                .get("no-proxy")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        } else {
            http_prof.bypass
        };
        let init_p2p_server = if p2p_prof.server.is_empty() {
            config
                .get("p2p-proxy")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        } else {
            p2p_prof.server
        };
        let init_p2p_bypass = if p2p_prof.bypass.is_empty() {
            config
                .get("p2p-no-proxy")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        } else {
            p2p_prof.bypass
        };

        let search_ph = t.t("preferences.search-placeholder");
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder(search_ph));
        cx.subscribe(&search_input, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        let dir_input = mk("/Downloads", "dir", window, cx);
        let proxy_input = mk_val("http://127.0.0.1:7890", init_http_server, window, cx);
        let multiline = |ph: String, val: String, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(2)
                    .placeholder(ph)
                    .default_value(val)
            })
        };
        let bypass_hint = t.t("preferences.proxy-bypass-input-tips");
        let no_proxy_input = multiline(bypass_hint.clone(), init_http_bypass, window, cx);
        let p2p_proxy_input = mk_val("socks5://127.0.0.1:1080", init_p2p_server, window, cx);
        let p2p_no_proxy_input = multiline(bypass_hint, init_p2p_bypass, window, cx);
        let doh_url_input = mk(
            "https://cloudflare-dns.com/dns-query",
            "doh-url",
            window,
            cx,
        );
        let bt_tracker_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .placeholder(t.t("preferences.bt-tracker-input-tips"))
                .default_value(
                    config
                        .get("bt-tracker")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .replace(',', "\n"),
                )
        });
        let rpc_host = Self::rpc_host_select(&config, &t, window, cx);
        let rpc_port_input = mk("16800", "rpc-listen-port", window, cx);
        let rpc_secret_input = mk("", "rpc-secret", window, cx);
        rpc_secret_input.update(cx, |s, cx| s.set_masked(true, window, cx));
        let pbh_port_input = mk("16801", "pbh-listen-port", window, cx);
        let pbh_secret_input = mk("", "pbh-rpc-secret", window, cx);
        pbh_secret_input.update(cx, |s, cx| s.set_masked(true, window, cx));
        let dl_limit_input = mk("0", "max-overall-download-limit", window, cx);
        let ul_limit_input = mk("0", "max-overall-upload-limit", window, cx);
        let max_concurrent_input = mk("5", "max-concurrent-downloads", window, cx);
        let split_input = mk("16", "split", window, cx);
        let bt_port_input = mk("21301", "listen-port", window, cx);
        let dht_port_input = mk("26701", "dht-listen-port", window, cx);
        let ed2k_port_input = mk("4662", "ed2k-port", window, cx);
        let seed_ratio_input = mk("2.0", "seed-ratio", window, cx);
        let seed_time_input = mk("2880", "seed-time", window, cx);
        let ua_input = multiline(
            "User-Agent".into(),
            config["user-agent"].as_str().unwrap_or_default().to_owned(),
            window,
            cx,
        );
        let cookie_url_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://example.com"));
        let sync_server_input = mk(
            "https://api.risuko.app",
            "cloud-sync-server-url",
            window,
            cx,
        );
        let script_cmd_input = mk(
            "/usr/local/bin/notify.sh",
            "completion-script-command",
            window,
            cx,
        );
        let script_args_input = mk(
            "--path {path} --status {status}",
            "completion-script-args",
            window,
            cx,
        );

        let usenet_name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t.t("preferences.usenet-profile-name-placeholder"))
        });
        let usenet_host_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("news.example.com"));
        let usenet_port_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("563");
            s.set_value("563", window, cx);
            s
        });
        let usenet_user_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(t.t("preferences.usenet-username")));
        let usenet_pass_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t.t("preferences.usenet-password"))
                .masked(true)
        });

        let sink_label_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(t.t("cloudSinks.labelPlaceholder")));
        let sink_endpoint_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://dav.example.com/"));
        let sink_bucket_input = cx.new(|cx| InputState::new(window, cx).placeholder("my-bucket"));
        let sink_user_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t.t("cloudSinks.username")));
        let sink_pass_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t.t("cloudSinks.password"))
                .masked(true)
        });

        let autostart_enabled = config
            .get("open-at-login")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let protocols = DefaultProtocolClients {
            supported: false,
            groups: BTreeMap::new(),
        };
        let mut view = Self {
            core,
            tab: PrefTab::Basic,
            tab_bounds: Rc::new(RefCell::new(PrefTabBounds::default())),
            config,
            search_input,
            dir_input,
            proxy_input,
            no_proxy_input,
            p2p_proxy_input,
            p2p_no_proxy_input,
            doh_url_input,
            bt_tracker_input,
            rpc_host,
            rpc_port_input,
            rpc_secret_input,
            pbh_port_input,
            pbh_secret_input,
            dl_limit_input,
            ul_limit_input,
            max_concurrent_input,
            split_input,
            bt_port_input,
            dht_port_input,
            ed2k_port_input,
            seed_ratio_input,
            seed_time_input,
            ua_input,
            cookie_url_input,
            sync_server_input,
            script_cmd_input,
            script_args_input,
            show_usenet_form: false,
            usenet_name_input,
            usenet_host_input,
            usenet_port_input,
            usenet_user_input,
            usenet_pass_input,
            usenet_security: "implicit-tls".to_string(),
            show_sink_form: false,
            sink_kind: SinkKindChoice::Webdav,
            sink_label_input,
            sink_endpoint_input,
            sink_bucket_input,
            sink_user_input,
            sink_pass_input,
            autostart_enabled,
            protocols,
            cookie_browsers: Vec::new(),
            upload_sinks: Vec::new(),
            default_sink_id: None,
            upload_rules: Vec::new(),
            upload_jobs_count: 0,
            confirm_action: None,

            busy: false,
            on_config_changed: Box::new(on_config_changed),
            on_open_login: Box::new(on_open_login),
        };
        view.load_async_metadata(window, cx);
        view
    }

    pub fn open_tab(&mut self, name: &str, cx: &mut Context<Self>) {
        self.tab = PrefTab::from_name(name);
        cx.notify();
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
        let mut root = match self.normalized_proxy() {
            Value::Object(m) => m,
            _ => Map::new(),
        };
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
            Value::String(self.proxy_input.read(cx).value().trim().to_string()),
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
            Value::String(self.p2p_proxy_input.read(cx).value().trim().to_string()),
        );
        p2p.insert(
            "bypass".into(),
            Value::String(self.p2p_no_proxy_input.read(cx).value().trim().to_string()),
        );
        root.insert("p2p".into(), Value::Object(p2p));
        Value::Object(root)
    }

    fn cfg_input_str(&self, key: &str) -> String {
        self.config
            .get(key)
            .map(|v| match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => String::new(),
            })
            .unwrap_or_default()
    }

    fn clear_usenet_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.usenet_name_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.usenet_host_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.usenet_port_input
            .update(cx, |s, cx| s.set_value("563", window, cx));
        self.usenet_user_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.usenet_pass_input
            .update(cx, |s, cx| s.set_value("", window, cx));
    }

    fn clear_sink_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sink_label_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.sink_endpoint_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.sink_bucket_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.sink_user_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.sink_pass_input
            .update(cx, |s, cx| s.set_value("", window, cx));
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

    fn reload_inputs_from_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.config = self.core.get_config().unwrap_or_else(|_| json!({}));
        let cfg = self.config.clone();
        let norm_proxy =
            risuko_engine::config::normalize_proxy_config(cfg.get("proxy").unwrap_or(&Value::Null));
        let profiles = risuko_engine::config::proxy_profiles(&norm_proxy);
        let http_prof = profiles.http.unwrap_or_default();
        let p2p_prof = profiles.p2p.unwrap_or_default();
        let sync_field =
            |ent: &Entity<InputState>, key: &str, window: &mut Window, cx: &mut Context<Self>| {
                let val = cfg
                    .get(key)
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        _ => String::new(),
                    })
                    .unwrap_or_default();
                ent.update(cx, |s, cx| s.set_value(val, window, cx));
            };
        sync_field(&self.dir_input, "dir", window, cx);
        self.proxy_input
            .update(cx, |s, cx| s.set_value(http_prof.server, window, cx));
        self.no_proxy_input
            .update(cx, |s, cx| s.set_value(http_prof.bypass, window, cx));
        self.p2p_proxy_input
            .update(cx, |s, cx| s.set_value(p2p_prof.server, window, cx));
        self.p2p_no_proxy_input
            .update(cx, |s, cx| s.set_value(p2p_prof.bypass, window, cx));
        sync_field(&self.doh_url_input, "doh-url", window, cx);
        self.bt_tracker_input.update(cx, |s, cx| {
            s.set_value(
                cfg.get("bt-tracker")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .replace(',', "\n"),
                window,
                cx,
            );
        });
        self.rpc_host = Self::rpc_host_select(&cfg, &self.core.i18n(), window, cx);
        sync_field(&self.rpc_port_input, "rpc-listen-port", window, cx);
        sync_field(&self.rpc_secret_input, "rpc-secret", window, cx);
        sync_field(&self.pbh_port_input, "pbh-listen-port", window, cx);
        sync_field(&self.pbh_secret_input, "pbh-rpc-secret", window, cx);
        sync_field(
            &self.dl_limit_input,
            "max-overall-download-limit",
            window,
            cx,
        );
        sync_field(&self.ul_limit_input, "max-overall-upload-limit", window, cx);
        sync_field(
            &self.max_concurrent_input,
            "max-concurrent-downloads",
            window,
            cx,
        );
        sync_field(&self.split_input, "split", window, cx);
        sync_field(&self.bt_port_input, "listen-port", window, cx);
        sync_field(&self.dht_port_input, "dht-listen-port", window, cx);
        sync_field(&self.ed2k_port_input, "ed2k-port", window, cx);
        sync_field(&self.seed_ratio_input, "seed-ratio", window, cx);
        sync_field(&self.seed_time_input, "seed-time", window, cx);
        self.ua_input.update(cx, |s, cx| {
            s.set_value(
                cfg["user-agent"].as_str().unwrap_or_default().to_owned(),
                window,
                cx,
            )
        });
        sync_field(&self.sync_server_input, "cloud-sync-server-url", window, cx);
        sync_field(
            &self.script_cmd_input,
            "completion-script-command",
            window,
            cx,
        );
        sync_field(
            &self.script_args_input,
            "completion-script-args",
            window,
            cx,
        );
    }

    fn load_async_metadata(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = run_on_core(&self.core, |core| async move {
            let autostart = tokio::task::spawn_blocking(os_services::is_autostart_enabled)
                .await
                .unwrap_or(false);
            let protocols = tokio::task::spawn_blocking(protocol_handlers::query_default_clients)
                .await
                .unwrap_or_else(|_| DefaultProtocolClients {
                    supported: false,
                    groups: BTreeMap::new(),
                });
            let browsers: Vec<CookieBrowser> = core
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
            let jobs_len = core
                .list_upload_jobs()
                .await
                .as_array()
                .map(Vec::len)
                .unwrap_or(0);
            (
                autostart,
                protocols,
                browsers,
                sinks,
                default_sink,
                rules,
                jobs_len,
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok((autostart, protocols, browsers, sinks, default_sink, rules, jobs_len)) =
                rx.await
            {
                let _ = this.update(cx, |v, cx| {
                    v.autostart_enabled = autostart;
                    v.protocols = protocols;
                    v.cookie_browsers = browsers;
                    v.upload_sinks = sinks;
                    v.default_sink_id = default_sink;
                    v.upload_rules = rules;
                    v.upload_jobs_count = jobs_len;
                    cx.notify();
                });
            }
        })
        .detach();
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

    pub fn save_patch(&mut self, patch: Value, window: &mut Window, cx: &mut Context<Self>) {
        let rx = run_on_core(&self.core, |core| async move {
            core.save_preference(patch, false).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update_in(cx, |v, window, cx| {
                let t = v.core.i18n();
                match res {
                    Ok(Ok(_)) => {
                        v.config = v.core.get_config().unwrap_or_else(|_| json!({}));
                        apply_risuko_theme(&v.config, window.appearance(), cx);
                        (v.on_config_changed)(window, cx);
                        Tone::Success.msg(t.t("preferences.save-success-message"), cx);
                    }
                    Ok(Err(e)) => Tone::Error.show(e, cx),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_form_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut map = Map::new();
        let pairs = [
            ("dir", self.dir_input.read(cx).value().to_string()),
            ("doh-url", self.doh_url_input.read(cx).value().to_string()),
            (
                "bt-tracker",
                risuko_bt::torrent::split_tracker_list(&self.bt_tracker_input.read(cx).value())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            (
                "rpc-listen-port",
                self.rpc_port_input.read(cx).value().to_string(),
            ),
            (
                "rpc-secret",
                self.rpc_secret_input.read(cx).value().to_string(),
            ),
            (
                "pbh-listen-port",
                self.pbh_port_input.read(cx).value().to_string(),
            ),
            (
                "pbh-rpc-secret",
                self.pbh_secret_input.read(cx).value().to_string(),
            ),
            (
                "max-overall-download-limit",
                self.dl_limit_input.read(cx).value().to_string(),
            ),
            (
                "max-overall-upload-limit",
                self.ul_limit_input.read(cx).value().to_string(),
            ),
            (
                "max-concurrent-downloads",
                self.max_concurrent_input.read(cx).value().to_string(),
            ),
            ("split", self.split_input.read(cx).value().to_string()),
            (
                "listen-port",
                self.bt_port_input.read(cx).value().to_string(),
            ),
            (
                "dht-listen-port",
                self.dht_port_input.read(cx).value().to_string(),
            ),
            (
                "ed2k-port",
                self.ed2k_port_input.read(cx).value().to_string(),
            ),
            (
                "seed-ratio",
                self.seed_ratio_input.read(cx).value().to_string(),
            ),
            (
                "seed-time",
                self.seed_time_input.read(cx).value().to_string(),
            ),
            (
                "user-agent",
                super::header_value(&self.ua_input.read(cx).value()),
            ),
            (
                "completion-script-command",
                self.script_cmd_input.read(cx).value().to_string(),
            ),
            (
                "completion-script-args",
                self.script_args_input.read(cx).value().to_string(),
            ),
        ];
        for (k, val) in pairs {
            if val != self.cfg_input_str(k) {
                map.insert(k.to_string(), Value::String(val));
            }
        }

        if let Some(host) = self.rpc_host.read(cx).selected_value() {
            if *host != self.cfg_str("rpc-host", "127.0.0.1") {
                map.insert("rpc-host".into(), json!(host));
            }
        }
        let current_proxy = self.normalized_proxy();
        let next_proxy = risuko_engine::config::normalize_proxy_config(
            &self.build_updated_proxy(None, None, None, cx),
        );
        if next_proxy != current_proxy {
            map.insert("proxy".to_string(), next_proxy);
        }

        if map.is_empty() {
            Tone::Success.msg(self.core.i18n().t("preferences.save-success-message"), cx);
            cx.notify();
            return;
        }
        self.save_patch(Value::Object(map), window, cx);
    }

    fn random_port() -> String {
        let hex = risuko_engine::config::generate_rpc_secret();
        let n = u32::from_str_radix(&hex[..8], 16).unwrap_or(16800);
        let port = 10000 + (n % 50000);
        port.to_string()
    }

    fn random_secret() -> String {
        risuko_engine::config::generate_rpc_secret()
    }

    fn render_theme_switcher(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current = self.cfg_str("theme", "auto");
        let cards = [
            ("auto", t.t("preferences.theme-auto")),
            ("light", t.t("preferences.theme-light")),
            ("dark", t.t("preferences.theme-dark")),
        ];
        let mut row = h_flex().gap(px(14.));
        for (val, lbl) in cards {
            let active = current.eq_ignore_ascii_case(val);
            let val_s = val.to_string();
            let preview = match val {
                "light" => mini_shell_preview(false, palette.primary),
                "dark" => mini_shell_preview(true, palette.primary),
                _ => auto_shell_preview(palette.primary),
            };

            row = row.child(
                v_flex()
                    .id(SharedString::from(format!("theme-card-{val}")))
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.save_patch(json!({ "theme": val_s.clone() }), window, cx);
                    }))
                    .child(
                        div()
                            .rounded(px(6.))
                            .p(px(2.))
                            .border_2()
                            .border_color(if active {
                                palette.primary
                            } else {
                                palette.border
                            })
                            .child(preview),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_medium()
                            .text_color(if active {
                                palette.text_1
                            } else {
                                palette.text_2
                            })
                            .child(lbl),
                    )
                    .test_support(),
            );
        }
        row
    }
}

fn mini_shell_preview(dark: bool, primary: gpui_kit::Hsla) -> gpui_kit::Div {
    let bg = if dark { rgb(0x111111) } else { rgb(0xffffff) };
    let sb = if dark { rgb(0x161616) } else { rgb(0xf8f8f9) };
    let bar = if dark { rgb(0x282828) } else { rgb(0xe5e7eb) };
    h_flex()
        .w(px(84.))
        .h(px(52.))
        .rounded(px(4.))
        .child(
            v_flex()
                .w(px(22.))
                .h_full()
                .bg(sb)
                .rounded_tl(px(4.))
                .rounded_bl(px(4.))
                .p(px(4.))
                .gap(px(4.))
                .child(div().w(px(13.)).h(px(4.)).rounded(px(2.)).bg(primary))
                .child(div().w(px(13.)).h(px(3.)).rounded(px(1.)).bg(bar))
                .child(div().w(px(10.)).h(px(3.)).rounded(px(1.)).bg(bar)),
        )
        .child(
            v_flex()
                .flex_1()
                .h_full()
                .bg(bg)
                .rounded_tr(px(4.))
                .rounded_br(px(4.))
                .p(px(6.))
                .gap(px(5.))
                .child(div().w(px(24.)).h(px(4.)).rounded(px(2.)).bg(bar))
                .child(
                    v_flex()
                        .gap(px(3.))
                        .child(div().w_full().h(px(3.)).rounded_full().bg(primary))
                        .child(div().w(px(32.)).h(px(3.)).rounded_full().bg(bar)),
                )
                .child(
                    v_flex()
                        .gap(px(3.))
                        .child(
                            div()
                                .w(px(38.))
                                .h(px(3.))
                                .rounded_full()
                                .bg(primary.opacity(0.6)),
                        )
                        .child(div().w(px(26.)).h(px(3.)).rounded_full().bg(bar)),
                ),
        )
}

fn auto_shell_preview(primary: gpui_kit::Hsla) -> gpui_kit::Div {
    let l_bg = rgb(0xffffff);
    let l_sb = rgb(0xf8f8f9);
    let l_bar = rgb(0xe5e7eb);
    let d_bg = rgb(0x111111);
    let d_sb = rgb(0x161616);
    let d_bar = rgb(0x282828);
    h_flex()
        .w(px(84.))
        .h(px(52.))
        .rounded(px(4.))
        .child(
            v_flex()
                .w(px(13.))
                .h_full()
                .bg(l_sb)
                .rounded_tl(px(4.))
                .rounded_bl(px(4.))
                .p(px(3.))
                .gap(px(4.))
                .child(div().w_full().h(px(3.5)).rounded(px(1.5)).bg(primary))
                .child(div().w_full().h(px(2.5)).rounded(px(1.)).bg(l_bar))
                .child(div().w(px(5.)).h(px(2.5)).rounded(px(1.)).bg(l_bar)),
        )
        .child(
            v_flex()
                .w(px(29.))
                .h_full()
                .bg(l_bg)
                .p(px(5.))
                .gap(px(5.))
                .child(div().w(px(16.)).h(px(3.5)).rounded(px(1.5)).bg(l_bar))
                .child(
                    v_flex()
                        .gap(px(3.))
                        .child(div().w_full().h(px(3.)).rounded_full().bg(primary))
                        .child(div().w(px(14.)).h(px(3.)).rounded_full().bg(l_bar)),
                )
                .child(
                    v_flex()
                        .gap(px(3.))
                        .child(
                            div()
                                .w(px(17.))
                                .h(px(3.))
                                .rounded_full()
                                .bg(primary.opacity(0.6)),
                        )
                        .child(div().w(px(12.)).h(px(3.)).rounded_full().bg(l_bar)),
                ),
        )
        .child(
            v_flex()
                .w(px(13.))
                .h_full()
                .bg(d_sb)
                .p(px(3.))
                .gap(px(4.))
                .child(div().w_full().h(px(3.5)).rounded(px(1.5)).bg(primary))
                .child(div().w_full().h(px(2.5)).rounded(px(1.)).bg(d_bar))
                .child(div().w(px(5.)).h(px(2.5)).rounded(px(1.)).bg(d_bar)),
        )
        .child(
            v_flex()
                .w(px(29.))
                .h_full()
                .bg(d_bg)
                .rounded_tr(px(4.))
                .rounded_br(px(4.))
                .p(px(5.))
                .gap(px(5.))
                .child(div().w(px(16.)).h(px(3.5)).rounded(px(1.5)).bg(d_bar))
                .child(
                    v_flex()
                        .gap(px(3.))
                        .child(div().w_full().h(px(3.)).rounded_full().bg(primary))
                        .child(div().w(px(14.)).h(px(3.)).rounded_full().bg(d_bar)),
                )
                .child(
                    v_flex()
                        .gap(px(3.))
                        .child(
                            div()
                                .w(px(17.))
                                .h(px(3.))
                                .rounded_full()
                                .bg(primary.opacity(0.6)),
                        )
                        .child(div().w(px(12.)).h(px(3.)).rounded_full().bg(d_bar)),
                ),
        )
}

impl Render for PreferencesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let rtl = t.is_rtl();
        let search_q = self.search_input.read(cx).value().to_string();
        let has_search = !search_q.trim().is_empty();
        let (body_tab, opacity, offset) = page_swap("pref-tab-content", self.tab, window, cx);
        let search_hits: Vec<PreferenceSearchEntry> = if has_search {
            self.core.search_preferences(&search_q, true)
        } else {
            Vec::new()
        };

        let tabs: &[(PrefTab, &'static str, &'static str, IconName)] = &[
            (
                PrefTab::Basic,
                "pref-tab-basic",
                "preferences.basic",
                IconName::SlidersHorizontal,
            ),
            (
                PrefTab::Appearance,
                "pref-tab-appearance",
                "preferences.appearance",
                IconName::Palette,
            ),
            (
                PrefTab::Advanced,
                "pref-tab-advanced",
                "preferences.advanced",
                IconName::Wrench,
            ),
            (
                PrefTab::Usenet,
                "pref-tab-usenet",
                "preferences.usenet",
                IconName::Radio,
            ),
            (
                PrefTab::CloudSinks,
                "pref-tab-sinks",
                "preferences.cloudSinks",
                IconName::Cloud,
            ),
            (
                PrefTab::Sync,
                "pref-tab-sync",
                "subnav.sync",
                IconName::RefreshCw,
            ),
        ];

        let active_ix = self.tab.index();
        let (target_x, target_w, use_gliding_pill) = {
            let mut b = self.tab_bounds.borrow_mut();
            let (tx, _ty, tw) = b.tabs[active_ix];
            let single_row = b.tabs.iter().all(|t| t.2 > 0.0)
                && b.tabs.iter().all(|t| (t.1 - b.tabs[0].1).abs() < 4.0);
            let rel_x = (tx - b.strip_origin.0).max(0.0);
            if single_row && tw > 0.0 {
                b.placed = (rel_x, tw);
                (rel_x, tw, true)
            } else {
                (0.0, 0.0, false)
            }
        };
        let pill_x = glide_pill("settings-tab-pill-x", px(target_x), window, cx);
        let pill_w = glide_pill("settings-tab-pill-w", px(target_w), window, cx);
        let pill_bg = if palette.is_dark {
            palette.surface_2
        } else {
            palette.bg
        };
        let usenet_form_sample = inline_presence(
            "pref-add-usenet",
            !has_search && self.tab == PrefTab::Usenet && self.show_usenet_form,
            150,
            110,
            window,
            cx,
        );
        let sink_form_sample = inline_presence(
            "pref-add-sink",
            !has_search && self.tab == PrefTab::CloudSinks && self.show_sink_form,
            150,
            110,
            window,
            cx,
        );

        let bounds_for_strip = self.tab_bounds.clone();
        let mut tab_strip = h_flex()
            .relative()
            .flex_wrap()
            .items_center()
            .gap(px(2.))
            .p(px(3.))
            .rounded(px(8.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.surface_1)
            .child(
                canvas(
                    move |bounds, _, _| {
                        bounds_for_strip.borrow_mut().strip_origin =
                            (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            );
        if use_gliding_pill {
            tab_strip = tab_strip.child(
                div()
                    .absolute()
                    .top(px(3.))
                    .left(pill_x)
                    .w(pill_w)
                    .h(px(28.))
                    .rounded(px(5.))
                    .bg(pill_bg)
                    .border_1()
                    .border_color(palette.border),
            );
        }
        let weak_view = cx.entity().downgrade();
        for (idx, &(tb, id, key, icon)) in tabs.iter().enumerate() {
            let active = self.tab == tb;
            let bounds_for_tab = self.tab_bounds.clone();
            let weak_for_tab = weak_view.clone();
            tab_strip = tab_strip.child(
                h_flex()
                    .id(id)
                    .relative()
                    .h(px(28.))
                    .px(px(12.))
                    .rounded(px(5.))
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .when(!use_gliding_pill && active, |el| {
                        el.bg(pill_bg).border_1().border_color(palette.border)
                    })
                    .when(!active, |el| el.hover(|s| s.text_color(palette.text_1)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = tb;
                        cx.notify();
                    }))
                    .child(
                        canvas(
                            move |bounds, window, cx| {
                                let bx = f32::from(bounds.origin.x);
                                let by = f32::from(bounds.origin.y);
                                let bw = f32::from(bounds.size.width);
                                let mut b = bounds_for_tab.borrow_mut();
                                b.tabs[idx] = (bx, by, bw);
                                if active {
                                    let rel_x = (bx - b.strip_origin.0).max(0.0);
                                    let all_measured = b.tabs.iter().all(|t| t.2 > 0.0);
                                    let single_row = all_measured
                                        && b.tabs.iter().all(|t| (t.1 - b.tabs[0].1).abs() < 4.0);
                                    if single_row
                                        && ((rel_x - b.placed.0).abs() > 0.5
                                            || (bw - b.placed.1).abs() > 0.5)
                                    {
                                        b.placed = (rel_x, bw);
                                        let weak = weak_for_tab.clone();
                                        window.defer(cx, move |_, cx| {
                                            let _ = weak.update(cx, |_, cx| cx.notify());
                                        });
                                    }
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .child(Icon::new(icon).size(px(14.)).text_color(if active {
                        palette.primary
                    } else {
                        palette.text_3
                    }))
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_size(px(12.5))
                            .font_medium()
                            .text_color(if active {
                                palette.text_1
                            } else {
                                palette.text_2
                            })
                            .child(t.t(key)),
                    )
                    .test_support(),
            );
        }

        let side_px = if window.viewport_size().width < px(680.) {
            px(20.)
        } else {
            px(36.)
        };

        #[cfg(not(target_os = "macos"))]
        let header_pr = px(128.);
        #[cfg(target_os = "macos")]
        let header_pr = px(0.);

        let header = h_flex()
            .mx(side_px)
            .pt(px(8.))
            .pb(px(8.))
            .pr(header_pr)
            .border_b_1()
            .border_color(palette.border)
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
                div()
                    .id("pref-page-title")
                    .text_size(px(15.))
                    .font_semibold()
                    .text_color(palette.text_1)
                    .child(t.t("subnav.preferences"))
                    .test_support(),
            )
            .child(
                div()
                    .id("pref-search-input")
                    .w(px(280.))
                    .max_w_full()
                    .child(search_input(&self.search_input, palette, 32.))
                    .test_support(),
            );

        let mut form_inner = v_flex()
            .w_full()
            .max_w(px(720.))
            .mx_auto()
            .px(px(28.))
            .pt(px(20.))
            .pb(px(100.))
            .gap(px(24.));

        if has_search {
            if search_hits.is_empty() {
                form_inner = form_inner.child(
                    v_flex()
                        .py(px(48.))
                        .items_center()
                        .text_size(px(13.))
                        .text_color(palette.text_3)
                        .child(t.t("preferences.search-no-results")),
                );
            } else {
                let mut hits_col = v_flex().id("pref-search-results").gap(px(6.));
                hits_col = hits_col.child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette.text_3)
                        .mb(px(4.))
                        .child(t.t_args(
                            "preferences.search-results",
                            &[("count", &search_hits.len().to_string())],
                        )),
                );
                for hit in search_hits.iter().take(24) {
                    let target_tab = PrefTab::from_search_tab(hit.tab);
                    let tab_name = t.t(target_tab.label_key());
                    hits_col = hits_col.child(
                        h_flex()
                            .id(SharedString::from(format!("pref-hit-{}", hit.id)))
                            .px(px(12.))
                            .py(px(10.))
                            .rounded(px(8.))
                            .bg(palette.surface_1)
                            .border_1()
                            .border_color(palette.border)
                            .hover(|s| s.border_color(palette.border_strong).bg(palette.surface_2))
                            .cursor_pointer()
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.tab = target_tab;
                                this.search_input
                                    .update(cx, |s, cx| s.set_value("", window, cx));
                                cx.notify();
                            }))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .child(
                                        h_flex()
                                            .w(px(28.))
                                            .h(px(28.))
                                            .rounded(px(6.))
                                            .bg(palette.primary_soft)
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                Icon::new(IconName::SlidersHorizontal)
                                                    .size(px(14.))
                                                    .text_color(palette.primary),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .gap(px(1.))
                                            .child(
                                                div()
                                                    .text_size(px(13.))
                                                    .font_medium()
                                                    .text_color(palette.text_1)
                                                    .child(hit.label.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.))
                                                    .text_color(palette.text_3)
                                                    .child(tab_name),
                                            ),
                                    ),
                            )
                            .child(
                                Icon::new(IconName::ArrowRight)
                                    .size(px(14.))
                                    .text_color(palette.text_3),
                            ),
                    );
                }
                form_inner = form_inner.child(hits_col.test_support());
            }
        } else {
            match body_tab {
                PrefTab::Appearance => {
                    let current_locale = self.cfg_str("locale", "en-US");
                    let current_font = self.cfg_str("font-family", "system");
                    let current_size = self.cfg_str("font-size", "default");
                    let current_style = self.cfg_str("task-list-style", "compact");
                    let sidebar_collapsed = self.cfg_bool("sidebar-collapsed", false);
                    let tray_speed = self.cfg_bool("tray-speedometer", false);
                    let hide_menu = self.cfg_bool("hide-app-menu", false);
                    let run_mode = self.cfg_i64("run-mode", 1);

                    let mut lang_chips = h_flex().flex_wrap().gap(px(5.));
                    for opt in AVAILABLE_LOCALES {
                        let tag = opt.tag;
                        let active = current_locale.eq_ignore_ascii_case(tag);
                        lang_chips = lang_chips.child(
                            div()
                                .id(SharedString::from(format!("lang-{tag}")))
                                .px(px(9.))
                                .py(px(5.))
                                .rounded(px(6.))
                                .cursor_pointer()
                                .text_size(px(12.))
                                .bg(if active {
                                    palette.primary
                                } else {
                                    palette.surface_2
                                })
                                .text_color(if active {
                                    gpui_kit::white()
                                } else {
                                    palette.text_1
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.save_patch(json!({ "locale": tag }), window, cx);
                                }))
                                .child(opt.native_label)
                                .test_support(),
                        );
                    }

                    let fonts = [
                        ("system", t.t("preferences.font-family-system")),
                        ("rounded", t.t("preferences.font-family-rounded")),
                        ("serif", t.t("preferences.font-family-serif")),
                        ("mono", t.t("preferences.font-family-mono")),
                    ];
                    let active_font_idx = fonts
                        .iter()
                        .position(|(v, _)| current_font.eq_ignore_ascii_case(v))
                        .unwrap_or(0);
                    let mut font_inner = h_flex().relative().w_full().h(px(28.)).child(
                        segmented_pill_overlay(
                            "pref-font-pill",
                            active_font_idx,
                            fonts.len(),
                            rtl,
                            palette.bg,
                            px(6.),
                            window,
                            cx,
                        )
                        .shadow_xs(),
                    );
                    for (val, lbl) in fonts {
                        let active = current_font.eq_ignore_ascii_case(val);
                        font_inner = font_inner.child(
                            h_flex()
                                .id(SharedString::from(format!("font-{val}")))
                                .relative()
                                .flex_1()
                                .h_full()
                                .px(px(10.))
                                .rounded(px(6.))
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_size(px(12.))
                                .font_medium()
                                .when(active, |el| el.text_color(palette.text_1))
                                .when(!active, |el| {
                                    el.text_color(palette.text_2)
                                        .hover(|s| s.text_color(palette.text_1))
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.save_patch(json!({ "font-family": val }), window, cx);
                                }))
                                .child(lbl),
                        );
                    }
                    let font_seg = h_flex()
                        .p(px(3.))
                        .rounded(px(8.))
                        .bg(palette.surface_2)
                        .child(font_inner);

                    let sizes = [
                        ("small", t.t("preferences.font-size-small-short")),
                        ("default", t.t("preferences.font-size-default-short")),
                        ("large", t.t("preferences.font-size-large-short")),
                        (
                            "extra-large",
                            t.t("preferences.font-size-extra-large-short"),
                        ),
                    ];
                    let active_size_idx = sizes
                        .iter()
                        .position(|(v, _)| {
                            current_size.eq_ignore_ascii_case(v)
                                || (*v == "default" && current_size == "medium")
                        })
                        .unwrap_or(1);
                    let mut size_inner = h_flex().relative().w_full().h(px(28.)).child(
                        segmented_pill_overlay(
                            "pref-size-pill",
                            active_size_idx,
                            sizes.len(),
                            rtl,
                            palette.bg,
                            px(6.),
                            window,
                            cx,
                        )
                        .shadow_xs(),
                    );
                    for (val, lbl) in sizes {
                        let active = current_size.eq_ignore_ascii_case(val)
                            || (val == "default" && current_size == "medium");
                        size_inner = size_inner.child(
                            h_flex()
                                .id(SharedString::from(format!("fsize-{val}")))
                                .relative()
                                .flex_1()
                                .h_full()
                                .px(px(10.))
                                .rounded(px(6.))
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_size(px(12.))
                                .font_medium()
                                .when(active, |el| el.text_color(palette.text_1))
                                .when(!active, |el| {
                                    el.text_color(palette.text_2)
                                        .hover(|s| s.text_color(palette.text_1))
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.save_patch(json!({ "font-size": val }), window, cx);
                                }))
                                .child(lbl),
                        );
                    }
                    let size_seg = h_flex()
                        .p(px(3.))
                        .rounded(px(8.))
                        .bg(palette.surface_2)
                        .child(size_inner);

                    let list_styles = [
                        ("compact", t.t("preferences.task-list-style-compact")),
                        ("card", t.t("preferences.task-list-style-card")),
                    ];
                    let active_style_idx = list_styles
                        .iter()
                        .position(|(v, _)| current_style.eq_ignore_ascii_case(v))
                        .unwrap_or(0);
                    let mut style_inner = h_flex().relative().w_full().h(px(28.)).child(
                        segmented_pill_overlay(
                            "pref-style-pill",
                            active_style_idx,
                            list_styles.len(),
                            rtl,
                            palette.bg,
                            px(6.),
                            window,
                            cx,
                        )
                        .shadow_xs(),
                    );
                    for (val, lbl) in list_styles {
                        let active = current_style.eq_ignore_ascii_case(val);
                        style_inner = style_inner.child(
                            h_flex()
                                .id(SharedString::from(format!("list-style-{val}")))
                                .relative()
                                .flex_1()
                                .h_full()
                                .rounded(px(6.))
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_size(px(12.))
                                .font_medium()
                                .when(active, |el| el.text_color(palette.text_1))
                                .when(!active, |el| {
                                    el.text_color(palette.text_2)
                                        .hover(|s| s.text_color(palette.text_1))
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.save_patch(json!({ "task-list-style": val }), window, cx);
                                }))
                                .child(lbl),
                        );
                    }
                    let style_seg = h_flex()
                        .w(px(240.))
                        .p(px(3.))
                        .rounded(px(8.))
                        .bg(palette.surface_2)
                        .child(style_inner);

                    let mut window_sec = v_flex()
                        .gap(px(12.))
                        .child(left_switch_row(
                            "sw-sidebar-collapsed",
                            &t.t("preferences.sidebar-collapsed"),
                            Some(&t.t("preferences.sidebar-collapsed-description")),
                            sidebar_collapsed,
                            palette,
                            cx.listener(|this, val: &bool, window, cx| {
                                this.save_patch(json!({ "sidebar-collapsed": *val }), window, cx);
                            }),
                        ))
                        .child(
                            v_flex()
                                .gap(px(6.))
                                .child(field_label(&t.t("preferences.run-mode"), palette))
                                .child(
                                    h_flex()
                                        .w(px(320.))
                                        .p(px(3.))
                                        .rounded(px(8.))
                                        .bg(palette.surface_2)
                                        .gap(px(2.))
                                        .child(
                                            h_flex()
                                                .id("run-mode-standard")
                                                .flex_1()
                                                .h(px(28.))
                                                .rounded(px(6.))
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .text_size(px(12.))
                                                .when(run_mode == 1, |el| {
                                                    el.bg(palette.bg)
                                                        .shadow_xs()
                                                        .text_color(palette.text_1)
                                                })
                                                .when(run_mode != 1, |el| {
                                                    el.text_color(palette.text_2)
                                                })
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.save_patch(
                                                        json!({ "run-mode": 1 }),
                                                        window,
                                                        cx,
                                                    );
                                                }))
                                                .child(t.t("preferences.run-mode-standard")),
                                        )
                                        .child(
                                            h_flex()
                                                .id("run-mode-tray")
                                                .flex_1()
                                                .h(px(28.))
                                                .rounded(px(6.))
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .text_size(px(12.))
                                                .when(run_mode != 1, |el| {
                                                    el.bg(palette.bg)
                                                        .shadow_xs()
                                                        .text_color(palette.text_1)
                                                })
                                                .when(run_mode == 1, |el| {
                                                    el.text_color(palette.text_2)
                                                })
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.save_patch(
                                                        json!({ "run-mode": 2 }),
                                                        window,
                                                        cx,
                                                    );
                                                }))
                                                .child(t.t("preferences.run-mode-tray")),
                                        ),
                                ),
                        );

                    #[cfg(target_os = "macos")]
                    {
                        window_sec = window_sec.child(left_switch_row(
                            "sw-tray-speed",
                            &t.t("preferences.tray-speedometer"),
                            None,
                            tray_speed,
                            palette,
                            cx.listener(|this, val: &bool, window, cx| {
                                this.save_patch(json!({ "tray-speedometer": *val }), window, cx);
                            }),
                        ));
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        let _ = tray_speed;
                        window_sec = window_sec.child(left_switch_row(
                            "sw-hide-app-menu",
                            &t.t("preferences.hide-app-menu"),
                            None,
                            hide_menu,
                            palette,
                            cx.listener(|this, val: &bool, window, cx| {
                                this.save_patch(json!({ "hide-app-menu": *val }), window, cx);
                            }),
                        ));
                    }
                    #[cfg(target_os = "macos")]
                    let _ = hide_menu;

                    form_inner = form_inner
                        .child(settings_section(
                            IconName::Palette,
                            &t.t("preferences.appearance-theme"),
                            rtl,
                            palette,
                            self.render_theme_switcher(&t, palette, cx),
                        ))
                        .child(settings_section(
                            IconName::Sparkles,
                            &t.t("preferences.appearance-typography"),
                            rtl,
                            palette,
                            v_flex()
                                .gap(px(10.))
                                .child(
                                    v_flex()
                                        .gap(px(6.))
                                        .child(field_label(
                                            &t.t("preferences.font-family"),
                                            palette,
                                        ))
                                        .child(font_seg),
                                )
                                .child(
                                    div()
                                        .p(px(12.))
                                        .rounded(px(8.))
                                        .bg(palette.surface_1)
                                        .border_1()
                                        .border_color(palette.border)
                                        .font_family(font_family_for_pref(&current_font))
                                        .text_size(px(font_size_for_pref(&current_size)))
                                        .text_color(palette.text_1)
                                        .child(t.t("preferences.font-family-sample")),
                                )
                                .child(
                                    v_flex()
                                        .gap(px(6.))
                                        .child(field_label(&t.t("preferences.font-size"), palette))
                                        .child(size_seg),
                                ),
                        ))
                        .child(settings_section(
                            IconName::LayoutList,
                            &t.t("preferences.task-list-style"),
                            rtl,
                            palette,
                            v_flex()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(palette.text_3)
                                        .child(t.t("preferences.task-list-style-description")),
                                )
                                .child(style_seg),
                        ))
                        .child(settings_section(
                            IconName::Settings2,
                            &t.t("preferences.language"),
                            rtl,
                            palette,
                            lang_chips,
                        ))
                        .child(settings_section(
                            IconName::Rows3,
                            &t.t("preferences.appearance-window"),
                            rtl,
                            palette,
                            window_sec,
                        ));
                }
                PrefTab::Basic => {
                    let autostart_on = self.autostart_enabled;
                    let resume_launch = self.cfg_bool("resume-all-when-app-launched", false);
                    let purge_start = self.cfg_bool("purge-record-on-start", false);
                    let auto_rename = self.cfg_bool("auto-file-renaming", true);
                    let remote_time = self.cfg_bool("use-remote-file-time", false);
                    let speed_limit_on = self
                        .config
                        .as_object()
                        .map(EngineMode::from_config)
                        .unwrap_or(EngineMode::Max)
                        == EngineMode::Limit;
                    let bt_save_meta = self.cfg_bool("bt-save-metadata", true);
                    let bt_subfolder = self.cfg_bool("bt-create-subfolder", true);
                    let bt_enc = self.cfg_bool("bt-force-encryption", true);
                    let keep_seeding = self.cfg_bool("keep-seeding", false);
                    let auto_retry = self.cfg_bool("auto-retry", true);
                    let low_speed = self.cfg_bool("auto-detect-low-speed-tasks", false);
                    let show_dl = self.cfg_bool("new-task-show-downloading", true);
                    let no_confirm_del = self.cfg_bool("no-confirm-before-delete-task", false);
                    let notify_done = self.cfg_bool("task-notification", true);
                    let clip_on = self.cfg_bool("clipboard-watch", true);
                    let prevent_sleep = self.cfg_bool("prevent-sleep-while-downloading", false);
                    let shutdown_done = self.cfg_bool("shutdown-when-complete", false);

                    form_inner = form_inner
                        .child(settings_section(
                            IconName::Play,
                            &t.t("preferences.startup"),
                            rtl,
                            palette,
                            v_flex()
                                .gap(px(10.))
                                .child(left_switch_row(
                                    "sw-autostart",
                                    &t.t("preferences.open-at-login"),
                                    None,
                                    autostart_on,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        let target = *val;
                                        let rx = run_on_core(&this.core, |_| async move {
                                            tokio::task::spawn_blocking(move || {
                                                os_services::set_autostart(target)
                                            })
                                            .await
                                            .map_err(|e| e.to_string())?
                                        });
                                        cx.spawn_in(window, async move |this, cx| {
                                            let res = rx.await;
                                            let _ = this.update_in(cx, |v, window, cx| match res {
                                                Ok(Ok(())) => {
                                                    v.autostart_enabled = target;
                                                    v.save_patch(
                                                        json!({ "open-at-login": target }),
                                                        window,
                                                        cx,
                                                    );
                                                }
                                                Ok(Err(e)) => {
                                                    Tone::Error.show(e, cx);
                                                    cx.notify();
                                                }
                                                Err(_) => {}
                                            });
                                        })
                                        .detach();
                                    }),
                                ))
                                .child(left_switch_row(
                                    "sw-resume-launch",
                                    &t.t("preferences.auto-resume-all"),
                                    None,
                                    resume_launch,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "resume-all-when-app-launched": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(left_switch_row(
                                    "sw-purge-start",
                                    &t.t("preferences.purge-record-on-start"),
                                    None,
                                    purge_start,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "purge-record-on-start": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                )),
                        ))
                        .child(settings_section(
                            IconName::Folder,
                            &t.t("preferences.default-dir"),
                            rtl,
                            palette,
                            v_flex()
                                .gap(px(10.))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(div().flex_1().child(
                                            control_input(&self.dir_input, palette).readonly(true),
                                        ))
                                        .child(
                                            h_flex()
                                                .id("pref-pick-dir")
                                                .h(px(32.))
                                                .px(px(12.))
                                                .rounded(px(6.))
                                                .border_1()
                                                .border_color(palette.border_strong)
                                                .items_center()
                                                .gap(px(6.))
                                                .cursor_pointer()
                                                .text_size(px(12.))
                                                .text_color(palette.text_1)
                                                .hover(|s| s.bg(palette.surface_2))
                                                .on_click(cx.listener(|_this, _, window, cx| {
                                                    let rx = prompt_directory(cx);
                                                    cx.spawn_in(window, async move |this, cx| {
                                                        if let Ok(Ok(Some(mut paths))) = rx.await {
                                                            if let Some(path) = paths.pop() {
                                                                let s = path
                                                                    .to_string_lossy()
                                                                    .into_owned();
                                                                let _ = this.update_in(
                                                                    cx,
                                                                    |v, window, cx| {
                                                                        v.dir_input.update(
                                                                            cx,
                                                                            |i, cx| {
                                                                                i.set_value(
                                                                                    s.clone(),
                                                                                    window,
                                                                                    cx,
                                                                                )
                                                                            },
                                                                        );
                                                                        v.save_patch(
                                                                            json!({ "dir": s }),
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    },
                                                                );
                                                            }
                                                        }
                                                    })
                                                    .detach();
                                                }))
                                                .child(
                                                    Icon::new(IconName::FolderOpen).size(px(14.)),
                                                )
                                                .child(t.t("app.browse")),
                                        ),
                                )
                                .child(left_switch_row(
                                    "sw-auto-rename",
                                    &t.t("preferences.auto-file-renaming"),
                                    Some(&t.t("preferences.auto-file-renaming-tips")),
                                    auto_rename,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "auto-file-renaming": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(left_switch_row(
                                    "sw-remote-time",
                                    &t.t("preferences.use-remote-file-time"),
                                    Some(&t.t("preferences.use-remote-file-time-tips")),
                                    remote_time,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "use-remote-file-time": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                )),
                        ))
                        .child(settings_section(
                            IconName::Download,
                            &t.t("preferences.transfer-settings"),
                            rtl,
                            palette,
                            v_flex()
                                .gap(px(10.))
                                .child(left_switch_row(
                                    "sw-speed-limit",
                                    &t.t("preferences.speed-limit-enabled"),
                                    Some(&t.t("preferences.speed-limit-enabled-description")),
                                    speed_limit_on,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        let mode = if *val {
                                            EngineMode::Limit
                                        } else {
                                            EngineMode::Max
                                        };
                                        this.save_patch(
                                            json!({ "engine-mode": mode.as_str() }),
                                            window,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(
                                    h_flex()
                                        .gap(px(12.))
                                        .child(div().flex_1().child(input_row(
                                            &t.t("preferences.transfer-speed-download"),
                                            &self.dl_limit_input,
                                            palette,
                                        )))
                                        .child(div().flex_1().child(input_row(
                                            &t.t("preferences.transfer-speed-upload"),
                                            &self.ul_limit_input,
                                            palette,
                                        ))),
                                ),
                        ))
                        .child(settings_section(
                            IconName::Magnet,
                            &t.t("preferences.bt-settings"),
                            rtl,
                            palette,
                            v_flex()
                                .gap(px(10.))
                                .child(left_switch_row(
                                    "sw-bt-meta",
                                    &t.t("preferences.bt-save-metadata"),
                                    None,
                                    bt_save_meta,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "bt-save-metadata": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(left_switch_row(
                                    "sw-bt-subfolder",
                                    &t.t("preferences.bt-create-subfolder"),
                                    Some(&t.t("preferences.bt-create-subfolder-tips")),
                                    bt_subfolder,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "bt-create-subfolder": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(left_switch_row(
                                    "sw-bt-enc",
                                    &t.t("preferences.bt-force-encryption"),
                                    None,
                                    bt_enc,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "bt-force-encryption": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(left_switch_row(
                                    "sw-keep-seeding",
                                    &t.t("preferences.keep-seeding"),
                                    None,
                                    keep_seeding,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "keep-seeding": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(
                                    h_flex()
                                        .gap(px(12.))
                                        .child(div().flex_1().child(input_row(
                                            &t.t("preferences.seed-ratio"),
                                            &self.seed_ratio_input,
                                            palette,
                                        )))
                                        .child(div().flex_1().child(input_row(
                                            &format!(
                                                "{} ({})",
                                                t.t("preferences.seed-time"),
                                                t.t("preferences.seed-time-unit")
                                            ),
                                            &self.seed_time_input,
                                            palette,
                                        ))),
                                ),
                        ))
                        .child(settings_section(
                            IconName::SlidersHorizontal,
                            &t.t("preferences.task-manage"),
                            rtl,
                            palette,
                            v_flex()
                                .gap(px(10.))
                                .child(
                                    h_flex()
                                        .gap(px(12.))
                                        .child(div().flex_1().child(input_row(
                                            &t.t("preferences.max-concurrent-downloads"),
                                            &self.max_concurrent_input,
                                            palette,
                                        )))
                                        .child(div().flex_1().child(input_row(
                                            &t.t("preferences.connections-per-task"),
                                            &self.split_input,
                                            palette,
                                        ))),
                                )
                                .child(left_switch_row(
                                    "sw-auto-retry",
                                    &t.t("preferences.auto-retry"),
                                    None,
                                    auto_retry,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(json!({ "auto-retry": *val }), window, cx);
                                    }),
                                ))
                                .child(left_switch_row(
                                    "sw-low-speed",
                                    &t.t("preferences.auto-detect-low-speed-tasks"),
                                    Some(&t.t("preferences.auto-detect-low-speed-tasks-tips")),
                                    low_speed,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "auto-detect-low-speed-tasks": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(left_switch_row(
                                    "sw-new-show-dl",
                                    &t.t("preferences.new-task-show-downloading"),
                                    None,
                                    show_dl,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "new-task-show-downloading": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(left_switch_row(
                                    "sw-no-confirm-del",
                                    &t.t("preferences.no-confirm-before-delete-task"),
                                    None,
                                    no_confirm_del,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "no-confirm-before-delete-task": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(left_switch_row(
                                    "sw-notify",
                                    &t.t("preferences.task-completed-notify"),
                                    None,
                                    notify_done,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "task-notification": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(left_switch_row(
                                    "sw-clip",
                                    &t.t("preferences.clipboard-watch"),
                                    Some(&t.t("preferences.clipboard-watch-tips")),
                                    clip_on,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "clipboard-watch": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(left_switch_row(
                                    "sw-prevent-sleep",
                                    &t.t("preferences.prevent-sleep-while-downloading"),
                                    Some(&t.t("preferences.prevent-sleep-while-downloading-tips")),
                                    prevent_sleep,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "prevent-sleep-while-downloading": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(left_switch_row(
                                    "sw-shutdown-done",
                                    &t.t("preferences.shutdown-when-complete"),
                                    Some(&t.t("preferences.shutdown-when-complete-tips")),
                                    shutdown_done,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "shutdown-when-complete": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                )),
                        ));
                }
                PrefTab::Advanced => {
                    let norm_proxy = self.normalized_proxy();
                    let proxy_profiles = risuko_engine::config::proxy_profiles(&norm_proxy);
                    let http_prof = proxy_profiles.http.unwrap_or_default();
                    let p2p_prof = proxy_profiles.p2p.unwrap_or_default();
                    let proxy_on = http_prof.enabled;
                    let p2p_proxy_on = p2p_prof.enabled;
                    let http_scopes = http_prof.scope;
                    let doh_on = self.cfg_bool("doh-enable", false);
                    let doh_fallback = self.cfg_bool("doh-fallback", true);
                    let doh_provider = self.cfg_str("doh-provider", "cloudflare");
                    let auto_sync_tr = self.cfg_bool("auto-sync-tracker", true);
                    let ed2k_kad = self.cfg_bool("ed2k-enable-kad", true);
                    let rpc_any_dir = self.cfg_bool("rpc-allow-any-dir", false);
                    let pbh_on = self.cfg_bool("pbh-enable", false);
                    let pbh_port_display = {
                        let v = self.pbh_port_input.read(cx).value().trim().to_string();
                        if v.is_empty() {
                            "16801".to_string()
                        } else {
                            v
                        }
                    };
                    let no_netrc = self.cfg_bool("no-netrc", false);
                    let script_on = self.cfg_bool("completion-script-enabled", false);

                    let mut proto_rows = v_flex().gap(px(8.));
                    for (grp, enabled) in &self.protocols.groups {
                        let grp_name = grp.clone();
                        let is_on = *enabled;
                        let key = match grp.as_str() {
                            "magnet" => "preferences.protocols-magnet",
                            "thunder" => "preferences.protocols-thunder",
                            "ed2k" => "preferences.protocols-ed2k",
                            "adc" => "preferences.protocols-adc",
                            "gnutella" => "preferences.protocols-gnutella",
                            "g2" => "preferences.protocols-g2",
                            _ => "preferences.protocols-default-client",
                        };
                        proto_rows = proto_rows.child(left_switch_row(
                            SharedString::from(format!("proto-{grp}")),
                            &t.t(key),
                            None,
                            is_on,
                            palette,
                            cx.listener(move |this, val: &bool, window, cx| {
                                let grp_req = grp_name.clone();
                                let enable = *val;
                                let rx = run_on_core(&this.core, |_| async move {
                                    tokio::task::spawn_blocking(move || {
                                        protocol_handlers::set_default_client(&grp_req, enable)
                                    })
                                    .await
                                    .map_err(|e| e.to_string())?
                                });
                                cx.spawn_in(window, async move |this, cx| {
                                    let res = rx.await;
                                    let _ = this.update(cx, |v, cx| {
                                        match res {
                                            Ok(Ok(updated)) => v.protocols = updated,
                                            Ok(Err(e)) => {
                                                let msg = if e
                                                    == "preferences.protocols-no-other-client"
                                                {
                                                    v.core.i18n().t(&e)
                                                } else {
                                                    e
                                                };
                                                Tone::Error.show(msg, cx);
                                            }
                                            Err(_) => {}
                                        }
                                        cx.notify();
                                    });
                                })
                                .detach();
                            }),
                        ));
                    }

                    let mut browsers_row = h_flex().gap(px(6.)).flex_wrap();
                    for b in &self.cookie_browsers {
                        let b_id = b.id.clone();
                        let b_name = b.name.clone();
                        browsers_row = browsers_row.child(
                            h_flex()
                                .id(SharedString::from(format!("imp-cookie-{b_id}")))
                                .h(px(28.))
                                .px(px(10.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(palette.border_strong)
                                .items_center()
                                .cursor_pointer()
                                .text_size(px(12.))
                                .text_color(palette.text_1)
                                .hover(|s| s.bg(palette.surface_2))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let raw_target =
                                        this.cookie_url_input.read(cx).value().trim().to_string();
                                    if raw_target.is_empty() {
                                        Tone::Error.show(
                                            this.core.i18n().t_args(
                                                "task.task-cookie-import-failed",
                                                &[("error", "URL required")],
                                            ),
                                            cx,
                                        );
                                        cx.notify();
                                        return;
                                    }
                                    let target_url = if raw_target.contains("://") {
                                        raw_target
                                    } else {
                                        format!("https://{raw_target}")
                                    };
                                    let browser_id = b_id.clone();
                                    let browser_lbl = b_name.clone();
                                    let rx = run_on_core(&this.core, |core| async move {
                                        core.import_browser_cookies(
                                            &browser_id,
                                            &target_url,
                                            true,
                                            None,
                                        )
                                        .await
                                    });
                                    cx.spawn_in(window, async move |this, cx| {
                                        let res = rx.await;
                                        let _ = this.update(cx, |v, cx| {
                                            let t = v.core.i18n();
                                            match res {
                                                Ok(Ok(summary)) => {
                                                    Tone::Success.show(
                                                        t.t_args(
                                                            "task.task-cookie-import-success",
                                                            &[
                                                                (
                                                                    "count",
                                                                    &summary.count.to_string(),
                                                                ),
                                                                ("browser", &browser_lbl),
                                                            ],
                                                        ),
                                                        cx,
                                                    );
                                                }
                                                Ok(Err(e)) => Tone::Error.show(e, cx),
                                                Err(_) => {}
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .detach();
                                }))
                                .child(b.name.clone()),
                        );
                    }
                    if self.cookie_browsers.is_empty() {
                        browsers_row = browsers_row.child(
                            div()
                                .text_size(px(12.))
                                .text_color(palette.text_3)
                                .child(t.t("task.task-cookie-import-no-browsers")),
                        );
                    }

                    let doh_providers = [
                        ("cloudflare", t.t("preferences.doh-provider-cloudflare")),
                        ("google", t.t("preferences.doh-provider-google")),
                        ("quad9", t.t("preferences.doh-provider-quad9")),
                        ("custom", t.t("preferences.doh-provider-custom")),
                    ];
                    let mut doh_chips = h_flex().gap(px(6.));
                    for (val, lbl) in doh_providers {
                        let active = doh_provider.eq_ignore_ascii_case(val);
                        doh_chips = doh_chips.child(
                            h_flex()
                                .id(SharedString::from(format!("doh-{val}")))
                                .h(px(26.))
                                .px(px(10.))
                                .rounded(px(6.))
                                .cursor_pointer()
                                .items_center()
                                .text_size(px(12.))
                                .bg(if active {
                                    palette.primary
                                } else {
                                    palette.surface_2
                                })
                                .text_color(if active {
                                    gpui_kit::white()
                                } else {
                                    palette.text_2
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let (preset_url, preset_boot) = DOH_PROVIDERS
                                        .iter()
                                        .find(|&&(id, _, _)| id.eq_ignore_ascii_case(val))
                                        .map(|&(_, u, b)| (u, b))
                                        .unwrap_or(("", ""));
                                    let next_url = if val == "custom" {
                                        this.doh_url_input.read(cx).value().trim().to_string()
                                    } else {
                                        this.doh_url_input.update(cx, |s, cx| {
                                            s.set_value(preset_url.to_string(), window, cx);
                                        });
                                        preset_url.to_string()
                                    };
                                    this.save_patch(
                                        json!({
                                            "doh-provider": val,
                                            "doh-url": next_url,
                                            "doh-bootstrap": preset_boot,
                                        }),
                                        window,
                                        cx,
                                    );
                                }))
                                .child(lbl),
                        );
                    }

                    let scope_opts = [
                        ("download", t.t("preferences.proxy-scope-download")),
                        ("update-app", t.t("preferences.proxy-scope-update-app")),
                        (
                            "update-trackers",
                            t.t("preferences.proxy-scope-update-trackers"),
                        ),
                    ];
                    let mut scope_row = h_flex().flex_wrap().gap(px(12.));
                    for (scope_id, scope_lbl) in scope_opts {
                        let checked = http_scopes.iter().any(|s| s == scope_id);
                        scope_row = scope_row.child(
                            Checkbox::new(SharedString::from(format!("proxy-scope-{scope_id}")))
                                .checked(checked)
                                .label(scope_lbl)
                                .on_click(cx.listener(move |this, val: &bool, window, cx| {
                                    let cur = risuko_engine::config::proxy_profiles(
                                        &this.normalized_proxy(),
                                    )
                                    .http
                                    .map(|h| h.scope)
                                    .unwrap_or_default();
                                    let mut next: Vec<String> =
                                        cur.into_iter().filter(|s| s != scope_id).collect();
                                    if *val {
                                        next.push(scope_id.to_string());
                                    }
                                    let proxy_val =
                                        this.build_updated_proxy(None, None, Some(next), cx);
                                    this.save_patch(json!({ "proxy": proxy_val }), window, cx);
                                })),
                        );
                    }

                    let log_dir_path = self.core.paths.log_dir.to_string_lossy().into_owned();
                    let log_dir_reveal = log_dir_path.clone();

                    form_inner = form_inner
                        .child(settings_section(
                            IconName::Network,
                            &t.t("preferences.proxy"),
                            rtl,
                            palette,
                            v_flex()
                                .gap(px(10.))
                                .child(left_switch_row(
                                    "sw-enable-proxy",
                                    &t.t("preferences.enable-proxy"),
                                    None,
                                    proxy_on,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        let proxy_val =
                                            this.build_updated_proxy(Some(*val), None, None, cx);
                                        this.save_patch(json!({ "proxy": proxy_val }), window, cx);
                                    }),
                                ))
                                .when(proxy_on, |col| {
                                    col.child(input_row(
                                        &t.t("preferences.proxy-http-profile"),
                                        &self.proxy_input,
                                        palette,
                                    ))
                                    .child(textarea_row(
                                        &t.t("preferences.proxy-bypass-input-tips"),
                                        &self.no_proxy_input,
                                        palette,
                                    ))
                                    .child(scope_row)
                                })
                                .child(left_switch_row(
                                    "sw-enable-p2p-proxy",
                                    &t.t("preferences.enable-p2p-proxy"),
                                    None,
                                    p2p_proxy_on,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        let proxy_val =
                                            this.build_updated_proxy(None, Some(*val), None, cx);
                                        this.save_patch(json!({ "proxy": proxy_val }), window, cx);
                                    }),
                                ))
                                .when(p2p_proxy_on, |col| {
                                    col.child(input_row(
                                        &t.t("preferences.proxy-p2p-profile"),
                                        &self.p2p_proxy_input,
                                        palette,
                                    ))
                                    .child(textarea_row(
                                        &t.t("preferences.proxy-p2p-tcp-bypass"),
                                        &self.p2p_no_proxy_input,
                                        palette,
                                    ))
                                }),
                        ))
                        .child(settings_section(
                            IconName::ShieldAlert,
                            &t.t("preferences.doh"),
                            rtl,
                            palette,
                            v_flex()
                                .gap(px(10.))
                                .child(left_switch_row(
                                    "sw-doh-enable",
                                    &t.t("preferences.doh-enable"),
                                    Some(&t.t("preferences.doh-tips")),
                                    doh_on,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(json!({ "doh-enable": *val }), window, cx);
                                    }),
                                ))
                                .child(doh_chips)
                                .child(input_row(
                                    &t.t("preferences.doh-url"),
                                    &self.doh_url_input,
                                    palette,
                                ))
                                .child(left_switch_row(
                                    "sw-doh-fallback",
                                    &t.t("preferences.doh-fallback"),
                                    Some(&t.t("preferences.doh-fallback-tips")),
                                    doh_fallback,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "doh-fallback": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                )),
                        ))
                        .child(settings_section(
                            IconName::Radar,
                            &t.t("preferences.bt-tracker"),
                            rtl,
                            palette,
                            v_flex()
                                .gap(px(10.))
                                .child(control_textarea(&self.bt_tracker_input, palette)
                                    .aria_label(t.t("preferences.bt-tracker")))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .justify_between()
                                        .child(left_switch_row(
                                            "sw-auto-sync-tr",
                                            &t.t("preferences.auto-sync-tracker"),
                                            None,
                                            auto_sync_tr,
                                            palette,
                                            cx.listener(|this, val: &bool, window, cx| {
                                                this.save_patch(
                                                    json!({ "auto-sync-tracker": *val }),
                                                    window,
                                                    cx,
                                                );
                                            }),
                                        ))
                                        .child(
                                            h_flex()
                                                .id("pref-sync-trackers")
                                                .h(px(28.))
                                                .px(px(12.))
                                                .rounded(px(6.))
                                                .bg(palette.primary)
                                                .hover(|s| s.bg(palette.primary_hover))
                                                .items_center()
                                                .gap(px(6.))
                                                .cursor_pointer()
                                                .text_size(px(12.))
                                                .font_medium()
                                                .text_color(gpui_kit::white())
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    if this.busy {
                                                        return;
                                                    }
                                                    this.busy = true;
                                                    cx.notify();
                                                    let configured: Vec<String> = this
                                                        .config
                                                        .get("tracker-source")
                                                        .and_then(Value::as_array)
                                                        .map(|arr| {
                                                            arr.iter()
                                                                .filter_map(|v| {
                                                                    v.as_str()
                                                                        .map(str::trim)
                                                                        .filter(|s| !s.is_empty())
                                                                        .map(str::to_string)
                                                                })
                                                                .collect()
                                                        })
                                                        .unwrap_or_default();
                                                    let urls: Vec<String> = if configured.is_empty()
                                                    {
                                                        TRACKER_SOURCE_OPTIONS
                                                            .iter()
                                                            .take(2)
                                                            .map(|o| o.url.to_string())
                                                            .collect()
                                                    } else {
                                                        configured
                                                    };
                                                    let rx = run_on_core(&this.core, |core| async move {
                                                        core.sync_trackers(urls).await
                                                    });
                                                    cx.spawn_in(window, async move |this, cx| {
                                                        let res = rx.await;
                                                        let _ = this.update_in(cx, |v, window, cx| {
                                                            v.busy = false;
                                                            match res {
                                                                Ok(Ok(merged)) => {
                                                                    v.config = v
                                                                        .core
                                                                        .get_config()
                                                                        .unwrap_or_else(|_| json!({}));
                                                                    v.bt_tracker_input.update(cx, |s, cx| {
                                                                        s.set_value(merged.replace(',', "\n"), window, cx);
                                                                    });
                                                                    Tone::Success.msg(v.core.i18n().t(
                                                                            "preferences.save-success-message",
                                                                        ), cx);
                                                                }
                                                                Ok(Err(e)) => Tone::Error.show(e, cx),
                                                                Err(_) => {}
                                                            }
                                                            cx.notify();
                                                        });
                                                    })
                                                    .detach();
                                                }))
                                                .child(if self.busy {
                                                    spinning_icon(
                                                        IconName::RefreshCw,
                                                        px(12.),
                                                        gpui_kit::white(),
                                                        "pref-sync-tr-spin",
                                                        cx,
                                                    )
                                                } else {
                                                    Icon::new(IconName::RefreshCw)
                                                        .size(px(12.))
                                                        .into_any_element()
                                                })
                                                .child(t.t("preferences.sync-tracker-tips")),
                                        ),
                                ),
                        ))
                        .child(settings_section(
                            IconName::Wrench,
                            &t.t("preferences.port"),
                            rtl,
                            palette,
                            v_flex()
                                .gap(px(10.))
                                .child(port_with_dice(
                                    "dice-bt-port",
                                    &t.t("preferences.bt-port"),
                                    &self.bt_port_input,
                                    palette,
                                    cx.listener(|this, _, window, cx| {
                                        let p = Self::random_port();
                                        this.bt_port_input
                                            .update(cx, |s, cx| s.set_value(p, window, cx));
                                    }),
                                ))
                                .child(port_with_dice(
                                    "dice-dht-port",
                                    &t.t("preferences.dht-port"),
                                    &self.dht_port_input,
                                    palette,
                                    cx.listener(|this, _, window, cx| {
                                        let p = Self::random_port();
                                        this.dht_port_input
                                            .update(cx, |s, cx| s.set_value(p, window, cx));
                                    }),
                                ))
                                .child(port_with_dice(
                                    "dice-ed2k-port",
                                    &t.t("preferences.ed2k-port"),
                                    &self.ed2k_port_input,
                                    palette,
                                    cx.listener(|this, _, window, cx| {
                                        let p = Self::random_port();
                                        this.ed2k_port_input
                                            .update(cx, |s, cx| s.set_value(p, window, cx));
                                    }),
                                ))
                                .child(left_switch_row(
                                    "sw-ed2k-kad",
                                    &t.t("preferences.ed2k-enable-kad"),
                                    Some(&t.t("preferences.ed2k-enable-kad-tips")),
                                    ed2k_kad,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "ed2k-enable-kad": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                )),
                        ))
                        .child(settings_section(
                            IconName::Link,
                            &t.t("preferences.rpc"),
                            rtl,
                            palette,
                            v_flex()
                                .gap(px(10.))
                                .child(v_flex().gap(px(4.))
                                    .child(field_label(&t.t("preferences.rpc-host"), palette))
                                    .child(Select::new(&self.rpc_host).accessibility_label(t.t("preferences.rpc-host")))
                                    .when(self.rpc_host.read(cx).selected_value().is_some_and(|h| !h.eq_ignore_ascii_case("localhost") && !h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())), |col| col.child(div().text_size(px(12.)).text_color(palette.warning).child(t.t("preferences.rpc-host-exposed-tips")))))
                                .child(port_with_dice(
                                    "dice-rpc-port",
                                    &t.t("preferences.rpc-listen-port"),
                                    &self.rpc_port_input,
                                    palette,
                                    cx.listener(|this, _, window, cx| {
                                        let p = Self::random_port();
                                        this.rpc_port_input
                                            .update(cx, |s, cx| s.set_value(p, window, cx));
                                    }),
                                ))
                                .child(
                                    v_flex()
                                        .gap(px(4.))
                                        .child(field_label(&t.t("preferences.rpc-secret"), palette))
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap(px(6.))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .child(control_input(&self.rpc_secret_input, palette).content_type(InputContentType::Password).mask_toggle().aria_label(t.t("preferences.rpc-secret"))),
                                                )
                                                .child(
                                                    h_flex()
                                                        .id("dice-rpc-secret")
                                                        .w(px(32.))
                                                        .h(px(32.))
                                                        .rounded(px(6.))
                                                        .border_1()
                                                        .border_color(palette.border_strong)
                                                        .items_center()
                                                        .justify_center()
                                                        .cursor_pointer()
                                                        .text_color(palette.text_2)
                                                        .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            let sec = Self::random_secret();
                                                            this.rpc_secret_input.update(cx, |s, cx| {
                                                                s.set_value(sec, window, cx);
                                                            });
                                                        }))
                                                        .child(Icon::new(IconName::Dices).size(px(14.))),
                                                )
                                                .child(
                                                    h_flex()
                                                        .id("copy-rpc-url")
                                                        .h(px(32.))
                                                        .px(px(10.))
                                                        .rounded(px(6.))
                                                        .border_1()
                                                        .border_color(palette.border_strong)
                                                        .items_center()
                                                        .gap(px(5.))
                                                        .cursor_pointer()
                                                        .text_size(px(11.5))
                                                        .text_color(palette.text_1)
                                                        .hover(|s| s.bg(palette.surface_2))
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            let host = this.cfg_str("rpc-host", "127.0.0.1");
                                                            let port: u16 = this
                                                                .rpc_port_input
                                                                .read(cx)
                                                                .value()
                                                                .trim()
                                                                .parse()
                                                                .unwrap_or(16800);
                                                            let secret = this
                                                                .rpc_secret_input
                                                                .read(cx)
                                                                .value()
                                                                .to_string();
                                                            let url = build_rpc_url(&host, port, &secret);
                                                            copy_to_clipboard(&this.core, url, cx);
                                                        }))
                                                        .child(Icon::new(IconName::Copy).size(px(12.)))
                                                        .child(t.t("preferences.copy-rpc-url")),
                                                ),
                                        ),
                                )
                                .child(left_switch_row(
                                    "sw-rpc-any-dir",
                                    &t.t("preferences.rpc-allow-any-dir"),
                                    Some(&t.t("preferences.rpc-allow-any-dir-tips")),
                                    rpc_any_dir,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "rpc-allow-any-dir": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(left_switch_row(
                                    "sw-pbh-enable",
                                    &t.t("preferences.pbh-enable"),
                                    Some(&t.t("preferences.pbh-enable-tips")),
                                    pbh_on,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        if *val {
                                            let cur_input = this
                                                .pbh_secret_input
                                                .read(cx)
                                                .value()
                                                .trim()
                                                .to_string();
                                            let cur_cfg = this.cfg_str("pbh-rpc-secret", "");
                                            if cur_input.is_empty() && cur_cfg.trim().is_empty() {
                                                let sec = Self::random_secret();
                                                this.pbh_secret_input.update(cx, |s, cx| {
                                                    s.set_value(sec.clone(), window, cx);
                                                });
                                                this.save_patch(
                                                    json!({
                                                        "pbh-enable": true,
                                                        "pbh-rpc-secret": sec,
                                                    }),
                                                    window,
                                                    cx,
                                                );
                                                return;
                                            }
                                        }
                                        this.save_patch(json!({ "pbh-enable": *val }), window, cx);
                                    }),
                                ))
                                .child(port_with_dice(
                                    "dice-pbh-port",
                                    &t.t("preferences.pbh-listen-port"),
                                    &self.pbh_port_input,
                                    palette,
                                    cx.listener(|this, _, window, cx| {
                                        let p = Self::random_port();
                                        this.pbh_port_input
                                            .update(cx, |s, cx| s.set_value(p, window, cx));
                                    }),
                                ))
                                .child(
                                    v_flex()
                                        .gap(px(4.))
                                        .child(field_label(&t.t("preferences.pbh-rpc-secret"), palette))
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap(px(6.))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .child(control_input(&self.pbh_secret_input, palette).content_type(InputContentType::Password).mask_toggle().aria_label(t.t("preferences.pbh-rpc-secret"))),
                                                )
                                                .child(
                                                    h_flex()
                                                        .id("dice-pbh-secret")
                                                        .w(px(32.))
                                                        .h(px(32.))
                                                        .rounded(px(6.))
                                                        .border_1()
                                                        .border_color(palette.border_strong)
                                                        .items_center()
                                                        .justify_center()
                                                        .cursor_pointer()
                                                        .text_color(palette.text_2)
                                                        .hover(|s| {
                                                            s.bg(palette.surface_2)
                                                                .text_color(palette.text_1)
                                                        })
                                                        .on_click(cx.listener(
                                                            |this, _, window, cx| {
                                                                let sec = Self::random_secret();
                                                                this.pbh_secret_input.update(
                                                                    cx,
                                                                    |s, cx| {
                                                                        s.set_value(
                                                                            sec, window, cx,
                                                                        );
                                                                    },
                                                                );
                                                            },
                                                        ))
                                                        .child(Icon::new(IconName::Dices).size(px(14.))),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_3)
                                                .child(t.t_args(
                                                    "preferences.pbh-endpoint-hint",
                                                    &[("port", &pbh_port_display)],
                                                )),
                                        ),
                                ),
                        ))
                        .child(settings_section(
                            IconName::FileText,
                            &t.t("preferences.cookies"),
                            rtl,
                            palette,
                            v_flex()
                                .gap(px(10.))
                                .child(textarea_row(
                                    &t.t("preferences.user-agent"),
                                    &self.ua_input,
                                    palette,
                                ))
                                .child(input_row(
                                    &t.t("preferences.saved-cookies-host"),
                                    &self.cookie_url_input,
                                    palette,
                                ))
                                .child(browsers_row)
                                .child(left_switch_row(
                                    "sw-no-netrc",
                                    &t.t("preferences.no-netrc"),
                                    Some(&t.t("preferences.no-netrc-tips")),
                                    no_netrc,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(json!({ "no-netrc": *val }), window, cx);
                                    }),
                                ))
                                .child(left_switch_row(
                                    "sw-script-enable",
                                    &t.t("preferences.completion-script-enabled"),
                                    Some(&t.t("preferences.completion-script-tips")),
                                    script_on,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "completion-script-enabled": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(input_row(
                                    &t.t("preferences.completion-script-command"),
                                    &self.script_cmd_input,
                                    palette,
                                ))
                                .child(input_row(
                                    &t.t("preferences.completion-script-args"),
                                    &self.script_args_input,
                                    palette,
                                )),
                        ))
                        .child(settings_section(
                            IconName::ExternalLink,
                            &t.t("preferences.download-protocol"),
                            rtl,
                            palette,
                            proto_rows,
                        ))
                        .child(settings_section(
                            IconName::Activity,
                            &t.t("preferences.developer"),
                            rtl,
                            palette,
                            v_flex()
                                .gap(px(12.))
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .items_center()
                                        .p(px(10.))
                                        .rounded(px(8.))
                                        .bg(palette.surface_1)
                                        .border_1()
                                        .border_color(palette.border)
                                        .gap(px(8.))
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .child(field_label(
                                                    &t.t("preferences.app-log-path"),
                                                    palette,
                                                ))
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .text_color(palette.text_3)
                                                        .truncate()
                                                        .child(log_dir_path),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .id("pref-reveal-logs")
                                                .h(px(28.))
                                                .px(px(10.))
                                                .rounded(px(6.))
                                                .border_1()
                                                .border_color(palette.border_strong)
                                                .items_center()
                                                .gap(px(5.))
                                                .cursor_pointer()
                                                .text_size(px(12.))
                                                .text_color(palette.text_1)
                                                .hover(|s| s.bg(palette.surface_2))
                                                .on_click(move |_, _, _| {
                                                    let _ = os_services::reveal_in_folder(
                                                        Path::new(&log_dir_reveal),
                                                    );
                                                })
                                                .child(Icon::new(IconName::Folder).size(px(13.)))
                                                .child(t.t("health.fixes.open-log-dir")),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .p(px(12.))
                                        .rounded(px(8.))
                                        .border_1()
                                        .border_color(palette.danger.opacity(0.45))
                                        .bg(palette.danger.opacity(0.05))
                                        .gap(px(10.))
                                        .child(
                                            h_flex()
                                                .gap(px(8.))
                                                .child(
                                                    h_flex()
                                                        .id("pref-reset-session")
                                                        .h(px(30.))
                                                        .px(px(12.))
                                                        .rounded(px(6.))
                                                        .border_1()
                                                        .border_color(palette.border_strong)
                                                        .bg(palette.bg)
                                                        .hover(|s| s.bg(palette.surface_2))
                                                        .items_center()
                                                        .cursor_pointer()
                                                        .text_size(px(12.))
                                                        .text_color(palette.text_1)
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.confirm_action =
                                                                Some(PrefConfirmAction::ResetSession);
                                                            cx.notify();
                                                        }))
                                                        .child(t.t("preferences.session-reset")),
                                                )
                                                .child(
                                                    h_flex()
                                                        .id("pref-factory-reset")
                                                        .h(px(30.))
                                                        .px(px(12.))
                                                        .rounded(px(6.))
                                                        .bg(palette.danger)
                                                        .hover(|s| {
                                                            s.bg(palette.danger.opacity(0.88))
                                                        })
                                                        .items_center()
                                                        .cursor_pointer()
                                                        .text_size(px(12.))
                                                        .font_medium()
                                                        .text_color(gpui_kit::white())
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.confirm_action =
                                                                Some(PrefConfirmAction::FactoryReset);
                                                            cx.notify();
                                                        }))
                                                        .child(t.t("preferences.factory-reset")),
                                                ),
                                        )
                                        .when_some(self.confirm_action, |col, action| {
                                            let prompt = match action {
                                                PrefConfirmAction::ResetSession => {
                                                    t.t("preferences.session-reset-confirm")
                                                }
                                                PrefConfirmAction::FactoryReset => {
                                                    t.t("preferences.factory-reset-confirm")
                                                }
                                            };
                                            col.child(
                                                h_flex()
                                                    .pt(px(8.))
                                                    .border_t_1()
                                                    .border_color(palette.danger.opacity(0.3))
                                                    .items_center()
                                                    .justify_between()
                                                    .gap(px(8.))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .text_size(px(12.))
                                                            .text_color(palette.text_1)
                                                            .child(prompt),
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .gap(px(6.))
                                                            .child(
                                                                h_flex()
                                                                    .id("pref-confirm-cancel")
                                                                    .h(px(26.))
                                                                    .px(px(10.))
                                                                    .rounded(px(6.))
                                                                    .border_1()
                                                                    .border_color(
                                                                        palette.border_strong,
                                                                    )
                                                                    .bg(palette.bg)
                                                                    .hover(|s| {
                                                                        s.bg(palette.surface_2)
                                                                    })
                                                                    .items_center()
                                                                    .cursor_pointer()
                                                                    .text_size(px(11.5))
                                                                    .text_color(palette.text_1)
                                                                    .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            this.confirm_action =
                                                                                None;
                                                                            cx.notify();
                                                                        },
                                                                    ))
                                                                    .child(t.t("app.cancel")),
                                                            )
                                                            .child(
                                                                h_flex()
                                                                    .id("pref-confirm-yes")
                                                                    .h(px(26.))
                                                                    .px(px(10.))
                                                                    .rounded(px(6.))
                                                                    .bg(palette.danger)
                                                                    .hover(|s| {
                                                                        s.bg(palette
                                                                            .danger
                                                                            .opacity(0.88))
                                                                    })
                                                                    .items_center()
                                                                    .cursor_pointer()
                                                                    .text_size(px(11.5))
                                                                    .font_medium()
                                                                    .text_color(gpui_kit::white())
                                                                    .on_click(cx.listener(
                                                                        move |this, _, window, cx| {
                                                                            if this.busy {
                                                                                return;
                                                                            }
                                                                            this.confirm_action =
                                                                                None;
                                                                            this.busy = true;
                                                                            cx.notify();
                                                                            match action {
                                                                                PrefConfirmAction::ResetSession => {
                                                                                    let rx = run_on_core(&this.core, |core| async move {
                                                                                        core.reset_session().await
                                                                                    });
                                                                                    cx.spawn_in(window, async move |this, cx| {
                                                                                        let res = rx.await;
                                                                                        let _ = this.update_in(cx, |v, window, cx| {
                                                                                            v.busy = false;
                                                                                            match res {
                                                                                                Ok(Ok(())) => {
                                                                                                    v.load_async_metadata(window, cx);
                                                                                                    (v.on_config_changed)(window, cx);
                                                                                                    Tone::Success.msg(v.core.i18n().t("preferences.save-success-message"), cx);
                                                                                                }
                                                                                                Ok(Err(e)) => Tone::Error.show(e, cx),
                                                                                                Err(_) => {}
                                                                                            }
                                                                                            cx.notify();
                                                                                        });
                                                                                    })
                                                                                    .detach();
                                                                                }
                                                                                PrefConfirmAction::FactoryReset => {
                                                                                    let rx = run_on_core(&this.core, |core| async move {
                                                                                        core.factory_reset().await
                                                                                    });
                                                                                    cx.spawn_in(window, async move |this, cx| {
                                                                                        let res = rx.await;
                                                                                        let _ = this.update_in(cx, |v, window, cx| {
                                                                                            v.busy = false;
                                                                                            match res {
                                                                                                Ok(Ok(())) => {
                                                                                                    v.reload_inputs_from_config(window, cx);
                                                                                                    v.load_async_metadata(window, cx);
                                                                                                    apply_risuko_theme(&v.config, window.appearance(), cx);
                                                                                                    (v.on_config_changed)(window, cx);
                                                                                                    Tone::Success.msg(v.core.i18n().t("preferences.save-success-message"), cx);
                                                                                                }
                                                                                                Ok(Err(e)) => Tone::Error.show(e, cx),
                                                                                                Err(_) => {}
                                                                                            }
                                                                                            cx.notify();
                                                                                        });
                                                                                    })
                                                                                    .detach();
                                                                                }
                                                                            }
                                                                        },
                                                                    ))
                                                                    .child(t.t("app.yes")),
                                                            ),
                                                    ),
                                            )
                                        }),
                                ),
                        ));
                }
                PrefTab::Usenet => {
                    let profiles: Vec<UsenetProviderProfile> = self
                        .config
                        .get("usenet-profiles")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or_default();
                    let cleanup = self.cfg_str("usenet-cleanup-mode", "keep");

                    let mut prof_list = v_flex().gap(px(8.));
                    if profiles.is_empty() {
                        prof_list = prof_list.child(
                            v_flex()
                                .p(px(16.))
                                .rounded(px(8.))
                                .bg(palette.surface_1)
                                .border_1()
                                .border_color(palette.border)
                                .gap(px(4.))
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_medium()
                                        .text_color(palette.text_1)
                                        .child(t.t("preferences.usenet-no-profiles")),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(palette.text_3)
                                        .child(t.t("preferences.usenet-no-profiles-tips")),
                                ),
                        );
                    } else {
                        for p in &profiles {
                            let pid = p.id.clone();
                            let p_for_test = p.clone();
                            prof_list = prof_list.child(
                                h_flex()
                                    .p(px(12.))
                                    .rounded(px(8.))
                                    .bg(palette.surface_1)
                                    .border_1()
                                    .border_color(palette.border)
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.))
                                    .child(
                                        v_flex()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .text_size(px(13.))
                                                    .font_medium()
                                                    .text_color(palette.text_1)
                                                    .child(p.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .text_color(palette.text_3)
                                                    .child(format!(
                                                        "{}:{} · {}",
                                                        p.host, p.port, p.security_mode
                                                    )),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap(px(6.))
                                            .child(
                                                h_flex()
                                                    .id(SharedString::from(format!(
                                                        "usenet-test-{pid}"
                                                    )))
                                                    .h(px(26.))
                                                    .px(px(10.))
                                                    .rounded(px(6.))
                                                    .border_1()
                                                    .border_color(palette.border_strong)
                                                    .items_center()
                                                    .cursor_pointer()
                                                    .text_size(px(11.5))
                                                    .text_color(palette.text_1)
                                                    .hover(|s| s.bg(palette.surface_2))
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            let prof = p_for_test.clone();
                                                            let rx = run_on_core(
                                                                &this.core,
                                                                |core| async move {
                                                                    core.usenet_test_profile(
                                                                        prof, None,
                                                                    )
                                                                    .await
                                                                },
                                                            );
                                                            cx.spawn_in(
                                                                window,
                                                                async move |this, cx| {
                                                                    let res = rx.await;
                                                                    let _ =
                                                                        this.update(cx, |_, cx| {
                                                                            match res {
                                                                                Ok(Ok(m)) => {
                                                                                    Tone::Success
                                                                                        .show(m, cx)
                                                                                }
                                                                                Ok(Err(e)) => {
                                                                                    Tone::Error
                                                                                        .show(e, cx)
                                                                                }
                                                                                Err(_) => {}
                                                                            }
                                                                            cx.notify();
                                                                        });
                                                                },
                                                            )
                                                            .detach();
                                                        },
                                                    ))
                                                    .child(t.t("preferences.usenet-test")),
                                            )
                                            .child(
                                                h_flex()
                                                    .id(SharedString::from(format!(
                                                        "usenet-rm-{pid}"
                                                    )))
                                                    .h(px(26.))
                                                    .px(px(10.))
                                                    .rounded(px(6.))
                                                    .border_1()
                                                    .border_color(palette.danger.opacity(0.4))
                                                    .items_center()
                                                    .cursor_pointer()
                                                    .text_size(px(11.5))
                                                    .text_color(palette.danger)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            let mut cur: Vec<
                                                                UsenetProviderProfile,
                                                            > = this
                                                                .config
                                                                .get("usenet-profiles")
                                                                .and_then(|v| {
                                                                    serde_json::from_value(
                                                                        v.clone(),
                                                                    )
                                                                    .ok()
                                                                })
                                                                .unwrap_or_default();
                                                            cur.retain(|x| x.id != pid);
                                                            let _ = this
                                                                .core
                                                                .usenet_remove_credentials(&pid);
                                                            this.save_patch(
                                                                json!({ "usenet-profiles": cur }),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                    .child(t.t("preferences.usenet-remove")),
                                            ),
                                    ),
                            );
                        }
                    }

                    let mut usenet_body = v_flex().gap(px(10.)).child(prof_list).child(
                        h_flex()
                            .id("usenet-toggle-add")
                            .h(px(30.))
                            .px(px(12.))
                            .rounded(px(6.))
                            .bg(palette.primary)
                            .hover(|s| s.bg(palette.primary_hover))
                            .items_center()
                            .gap(px(6.))
                            .w(px(160.))
                            .justify_center()
                            .cursor_pointer()
                            .text_size(px(12.))
                            .font_medium()
                            .text_color(gpui_kit::white())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_usenet_form = !this.show_usenet_form;
                                cx.notify();
                            }))
                            .child(Icon::new(IconName::Plus).size(px(14.)))
                            .child(t.t("preferences.usenet-add-profile")),
                    );

                    if usenet_form_sample.should_render() {
                        let p = usenet_form_sample.progress.clamp(0.0, 1.0);
                        let sec_opts = [
                            ("implicit-tls", t.t("preferences.usenet-tls")),
                            ("starttls", t.t("preferences.usenet-starttls")),
                            ("plain", t.t("preferences.usenet-plain")),
                        ];
                        let mut sec_row = h_flex().gap(px(6.));
                        for (val, lbl) in sec_opts {
                            let active = self.usenet_security == val;
                            sec_row = sec_row.child(
                                h_flex()
                                    .id(SharedString::from(format!("usenet-sec-{val}")))
                                    .h(px(26.))
                                    .px(px(10.))
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .items_center()
                                    .text_size(px(11.5))
                                    .bg(if active {
                                        palette.primary
                                    } else {
                                        palette.surface_2
                                    })
                                    .text_color(if active {
                                        gpui_kit::white()
                                    } else {
                                        palette.text_2
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.usenet_security = val.to_string();
                                        cx.notify();
                                    }))
                                    .child(lbl),
                            );
                        }
                        usenet_body = usenet_body.child(
                            v_flex()
                                .relative()
                                .top(px((1.0 - p) * -3.0))
                                .opacity(p)
                                .p(px(14.))
                                .rounded(px(8.))
                                .bg(palette.surface_1)
                                .border_1()
                                .border_color(palette.border)
                                .gap(px(10.))
                                .child(input_row(
                                    &t.t("preferences.usenet-profile-name"),
                                    &self.usenet_name_input,
                                    palette,
                                ))
                                .child(
                                    h_flex()
                                        .gap(px(8.))
                                        .child(div().flex_1().child(input_row(
                                            &t.t("preferences.usenet-profile-host"),
                                            &self.usenet_host_input,
                                            palette,
                                        )))
                                        .child(div().w(px(110.)).child(input_row(
                                            &t.t("preferences.usenet-profile-port"),
                                            &self.usenet_port_input,
                                            palette,
                                        ))),
                                )
                                .child(sec_row)
                                .child(
                                    h_flex()
                                        .gap(px(8.))
                                        .child(div().flex_1().child(input_row(
                                            &t.t("preferences.usenet-username"),
                                            &self.usenet_user_input,
                                            palette,
                                        )))
                                        .child(div().flex_1().child(input_row(
                                            &t.t("preferences.usenet-password"),
                                            &self.usenet_pass_input,
                                            palette,
                                        ))),
                                )
                                .child(
                                    h_flex()
                                        .gap(px(8.))
                                        .child(
                                            h_flex()
                                                .id("usenet-save-profile")
                                                .h(px(30.))
                                                .px(px(14.))
                                                .rounded(px(6.))
                                                .bg(palette.primary)
                                                .hover(|s| s.bg(palette.primary_hover))
                                                .items_center()
                                                .cursor_pointer()
                                                .text_size(px(12.))
                                                .font_medium()
                                                .text_color(gpui_kit::white())
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    let host = this.usenet_host_input.read(cx).value().trim().to_string();
                                                    if host.is_empty() {
                                                        Tone::Error.show(this.core.i18n().t("preferences.usenet-validation-host"), cx);
                                                        cx.notify();
                                                        return;
                                                    }
                                                    let name = {
                                                        let n = this.usenet_name_input.read(cx).value().trim().to_string();
                                                        if n.is_empty() { host.clone() } else { n }
                                                    };
                                                    let port: u16 = this.usenet_port_input.read(cx).value().trim().parse().unwrap_or(563);
                                                    let user = this.usenet_user_input.read(cx).value().to_string();
                                                    let pass = this.usenet_pass_input.read(cx).value().to_string();
                                                    let id = format!(
                                                        "usenet-{}",
                                                        SystemTime::now()
                                                            .duration_since(UNIX_EPOCH)
                                                            .map(|d| d.as_millis())
                                                            .unwrap_or(1)
                                                    );
                                                    let profile = UsenetProviderProfile {
                                                        id: id.clone(),
                                                        name,
                                                        host,
                                                        port,
                                                        security_mode: this.usenet_security.clone(),
                                                        enabled: true,
                                                        priority: 0,
                                                        max_connections: 8,
                                                        allow_plain: this.usenet_security == "plain",
                                                        deleted_at: None,
                                                        updated_at: None,
                                                    };
                                                    if let Err(err) = this.core.usenet_save_credentials(
                                                        &id,
                                                        (!user.is_empty()).then_some(user),
                                                        (!pass.is_empty()).then_some(pass),
                                                    ) {
                                                        Tone::Error.show(err, cx);
                                                        cx.notify();
                                                        return;
                                                    }
                                                    let mut cur: Vec<UsenetProviderProfile> = this
                                                        .config
                                                        .get("usenet-profiles")
                                                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                                                        .unwrap_or_default();
                                                    cur.push(profile);
                                                    this.clear_usenet_form(window, cx);
                                                    this.show_usenet_form = false;
                                                    this.save_patch(json!({ "usenet-profiles": cur }), window, cx);
                                                }))
                                                .child(t.t("app.save")),
                                        )
                                        .child(
                                            h_flex()
                                                .id("usenet-cancel-profile")
                                                .h(px(30.))
                                                .px(px(12.))
                                                .rounded(px(6.))
                                                .border_1()
                                                .border_color(palette.border_strong)
                                                .items_center()
                                                .cursor_pointer()
                                                .text_size(px(12.))
                                                .text_color(palette.text_2)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.clear_usenet_form(window, cx);
                                                    this.show_usenet_form = false;
                                                    cx.notify();
                                                }))
                                                .child(t.t("app.cancel")),
                                        ),
                                ),
                        );
                    }

                    form_inner = form_inner
                        .child(settings_section(
                            IconName::Radio,
                            &t.t("preferences.usenet-profiles"),
                            rtl,
                            palette,
                            usenet_body,
                        ))
                        .child(settings_section(
                            IconName::Trash,
                            &t.t("preferences.usenet-cleanup"),
                            rtl,
                            palette,
                            h_flex()
                                .gap(px(8.))
                                .child(
                                    h_flex()
                                        .id("usenet-clean-keep")
                                        .h(px(30.))
                                        .px(px(12.))
                                        .rounded(px(6.))
                                        .cursor_pointer()
                                        .items_center()
                                        .text_size(px(12.))
                                        .bg(if cleanup == "keep" {
                                            palette.primary
                                        } else {
                                            palette.surface_2
                                        })
                                        .text_color(if cleanup == "keep" {
                                            gpui_kit::white()
                                        } else {
                                            palette.text_2
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.save_patch(
                                                json!({ "usenet-cleanup-mode": "keep" }),
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child(t.t("preferences.usenet-cleanup-keep")),
                                )
                                .child(
                                    h_flex()
                                        .id("usenet-clean-par2")
                                        .h(px(30.))
                                        .px(px(12.))
                                        .rounded(px(6.))
                                        .cursor_pointer()
                                        .items_center()
                                        .text_size(px(12.))
                                        .bg(if cleanup == "par2" {
                                            palette.primary
                                        } else {
                                            palette.surface_2
                                        })
                                        .text_color(if cleanup == "par2" {
                                            gpui_kit::white()
                                        } else {
                                            palette.text_2
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.save_patch(
                                                json!({ "usenet-cleanup-mode": "par2" }),
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child(t.t("preferences.usenet-cleanup-par2")),
                                ),
                        ));
                }
                PrefTab::CloudSinks => {
                    let mut sinks_col = v_flex().gap(px(8.));
                    if self.upload_sinks.is_empty() {
                        sinks_col = sinks_col.child(
                            v_flex()
                                .p(px(16.))
                                .rounded(px(8.))
                                .bg(palette.surface_1)
                                .border_1()
                                .border_color(palette.border)
                                .gap(px(4.))
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_medium()
                                        .text_color(palette.text_1)
                                        .child(t.t("cloudSinks.empty")),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(palette.text_3)
                                        .child(t.t("cloudSinks.emptyHint")),
                                ),
                        );
                    } else {
                        for sink in &self.upload_sinks {
                            let sid = sink.id.clone();
                            let sid_t = sid.clone();
                            let sid_d = sid.clone();
                            let sid_r = sid.clone();
                            let is_def = self.default_sink_id.as_deref() == Some(sid.as_str());
                            let kind_lbl = match &sink.config {
                                SinkConfig::Webdav(_) => "WebDAV",
                                SinkConfig::S3(_) => "S3",
                                SinkConfig::Sftp(_) => "SFTP",
                                SinkConfig::Ftp(_) => "FTP",
                            };
                            sinks_col = sinks_col.child(
                                h_flex()
                                    .p(px(12.))
                                    .rounded(px(8.))
                                    .bg(palette.surface_1)
                                    .border_1()
                                    .border_color(palette.border)
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .child(
                                                div()
                                                    .text_size(px(13.))
                                                    .font_medium()
                                                    .text_color(palette.text_1)
                                                    .child(sink.label.clone()),
                                            )
                                            .child(
                                                div()
                                                    .px(px(6.))
                                                    .py(px(2.))
                                                    .rounded(px(4.))
                                                    .bg(palette.surface_2)
                                                    .text_size(px(10.5))
                                                    .text_color(palette.text_2)
                                                    .child(kind_lbl),
                                            )
                                            .when(is_def, |r| {
                                                r.child(
                                                    div()
                                                        .px(px(6.))
                                                        .py(px(2.))
                                                        .rounded(px(4.))
                                                        .bg(palette.primary_soft)
                                                        .text_size(px(10.5))
                                                        .text_color(palette.primary)
                                                        .child(t.t("cloudSinks.defaultBadge")),
                                                )
                                            }),
                                    )
                                    .child(
                                        h_flex()
                                            .gap(px(6.))
                                            .child(
                                                h_flex()
                                                    .id(SharedString::from(format!("sink-test-{sid}")))
                                                    .h(px(26.))
                                                    .px(px(9.))
                                                    .rounded(px(6.))
                                                    .border_1()
                                                    .border_color(palette.border_strong)
                                                    .items_center()
                                                    .cursor_pointer()
                                                    .text_size(px(11.5))
                                                    .text_color(palette.text_1)
                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                        let id = sid_t.clone();
                                                        let rx = run_on_core(&this.core, |core| async move {
                                                            core.test_upload_sink(&id).await
                                                        });
                                                        cx.spawn_in(window, async move |this, cx| {
                                                            let res = rx.await;
                                                            let _ = this.update(cx, |v, cx| {
                                                                let t = v.core.i18n();
                                                                match res {
                                                                    Ok(Ok(_)) => Tone::Success.show(t.t("cloudSinks.testOk"), cx),
                                                                    Ok(Err(e)) => Tone::Error.show(e, cx),
                                                                    Err(_) => Tone::Error.show(t.t("cloudSinks.testFail"), cx),
                                                                }
                                                                cx.notify();
                                                            });
                                                        })
                                                        .detach();
                                                    }))
                                                    .child(t.t("cloudSinks.test")),
                                            )
                                            .when(!is_def, |row| {
                                                row.child(
                                                    h_flex()
                                                        .id(SharedString::from(format!("sink-def-{sid}")))
                                                        .h(px(26.))
                                                        .px(px(9.))
                                                        .rounded(px(6.))
                                                        .border_1()
                                                        .border_color(palette.border_strong)
                                                        .items_center()
                                                        .cursor_pointer()
                                                        .text_size(px(11.5))
                                                        .text_color(palette.text_1)
                                                        .on_click(cx.listener(move |this, _, window, cx| {
                                                            let id = sid_d.clone();
                                                            let rx = run_on_core(&this.core, |core| async move {
                                                                core.set_default_upload_sink(Some(id)).await
                                                            });
                                                            cx.spawn_in(window, async move |this, cx| {
                                                                let res = rx.await;
                                                                let _ = this.update_in(cx, |v, window, cx| {
                                                                    match res {
                                                                        Ok(Ok(())) => v.load_async_metadata(window, cx),
                                                                        Ok(Err(e)) => {
                                                                            Tone::Error.show(e, cx);
                                                                            cx.notify();
                                                                        }
                                                                        Err(_) => {}
                                                                    }
                                                                });
                                                            })
                                                            .detach();
                                                        }))
                                                        .child(t.t("cloudSinks.makeDefault")),
                                                )
                                            })
                                            .child(
                                                h_flex()
                                                    .id(SharedString::from(format!("sink-del-{sid}")))
                                                    .h(px(26.))
                                                    .px(px(9.))
                                                    .rounded(px(6.))
                                                    .border_1()
                                                    .border_color(palette.danger.opacity(0.4))
                                                    .items_center()
                                                    .cursor_pointer()
                                                    .text_size(px(11.5))
                                                    .text_color(palette.danger)
                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                        let id = sid_r.clone();
                                                        let rx = run_on_core(&this.core, |core| async move {
                                                            core.remove_upload_sink(&id).await
                                                        });
                                                        cx.spawn_in(window, async move |this, cx| {
                                                            let res = rx.await;
                                                            let _ = this.update_in(cx, |v, window, cx| {
                                                                match res {
                                                                    Ok(Ok(())) => v.load_async_metadata(window, cx),
                                                                    Ok(Err(e)) => {
                                                                        Tone::Error.show(e, cx);
                                                                        cx.notify();
                                                                    }
                                                                    Err(_) => {}
                                                                }
                                                            });
                                                        })
                                                        .detach();
                                                    }))
                                                    .child(t.t("cloudSinks.delete")),
                                            ),
                                    ),
                            );
                        }
                    }

                    let mut sinks_body = v_flex().gap(px(10.)).child(sinks_col).child(
                        h_flex()
                            .id("sink-toggle-add")
                            .h(px(30.))
                            .px(px(12.))
                            .w(px(150.))
                            .rounded(px(6.))
                            .bg(palette.primary)
                            .hover(|s| s.bg(palette.primary_hover))
                            .items_center()
                            .justify_center()
                            .gap(px(6.))
                            .cursor_pointer()
                            .text_size(px(12.))
                            .font_medium()
                            .text_color(gpui_kit::white())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_sink_form = !this.show_sink_form;
                                cx.notify();
                            }))
                            .child(Icon::new(IconName::Plus).size(px(14.)))
                            .child(t.t("cloudSinks.addSink")),
                    );

                    if sink_form_sample.should_render() {
                        let p = sink_form_sample.progress.clamp(0.0, 1.0);
                        let kinds = [
                            (SinkKindChoice::Webdav, "WebDAV"),
                            (SinkKindChoice::S3, "S3"),
                            (SinkKindChoice::Sftp, "SFTP"),
                            (SinkKindChoice::Ftp, "FTP"),
                        ];
                        let mut k_row = h_flex().gap(px(6.));
                        for (k, lbl) in kinds {
                            let active = self.sink_kind == k;
                            k_row = k_row.child(
                                h_flex()
                                    .id(SharedString::from(format!("sink-kind-{k:?}")))
                                    .h(px(26.))
                                    .px(px(10.))
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .items_center()
                                    .text_size(px(11.5))
                                    .bg(if active {
                                        palette.primary
                                    } else {
                                        palette.surface_2
                                    })
                                    .text_color(if active {
                                        gpui_kit::white()
                                    } else {
                                        palette.text_2
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.sink_kind = k;
                                        cx.notify();
                                    }))
                                    .child(lbl),
                            );
                        }
                        sinks_body = sinks_body.child(
                            v_flex()
                                .relative()
                                .top(px((1.0 - p) * -3.0))
                                .opacity(p)
                                .p(px(14.))
                                .rounded(px(8.))
                                .bg(palette.surface_1)
                                .border_1()
                                .border_color(palette.border)
                                .gap(px(10.))
                                .child(k_row)
                                .child(input_row(
                                    &t.t("cloudSinks.label"),
                                    &self.sink_label_input,
                                    palette,
                                ))
                                .child(input_row(
                                    &t.t("cloudSinks.endpoint"),
                                    &self.sink_endpoint_input,
                                    palette,
                                ))
                                .when(self.sink_kind == SinkKindChoice::S3, |el| {
                                    el.child(input_row(
                                        &t.t("cloudSinks.s3Bucket"),
                                        &self.sink_bucket_input,
                                        palette,
                                    ))
                                })
                                .child(
                                    h_flex()
                                        .gap(px(8.))
                                        .child(div().flex_1().child(input_row(
                                            &t.t("cloudSinks.username"),
                                            &self.sink_user_input,
                                            palette,
                                        )))
                                        .child(div().flex_1().child(input_row(
                                            &t.t("cloudSinks.password"),
                                            &self.sink_pass_input,
                                            palette,
                                        ))),
                                )
                                .child(
                                    h_flex()
                                        .gap(px(8.))
                                        .child(
                                            h_flex()
                                                .id("sink-save-btn")
                                                .h(px(30.))
                                                .px(px(14.))
                                                .rounded(px(6.))
                                                .bg(palette.primary)
                                                .items_center()
                                                .cursor_pointer()
                                                .text_size(px(12.))
                                                .font_medium()
                                                .text_color(gpui_kit::white())
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    let label = this
                                                        .sink_label_input
                                                        .read(cx)
                                                        .value()
                                                        .trim()
                                                        .to_string();
                                                    let ep = this
                                                        .sink_endpoint_input
                                                        .read(cx)
                                                        .value()
                                                        .trim()
                                                        .to_string();
                                                    let user = this
                                                        .sink_user_input
                                                        .read(cx)
                                                        .value()
                                                        .to_string();
                                                    let pass = this
                                                        .sink_pass_input
                                                        .read(cx)
                                                        .value()
                                                        .to_string();
                                                    let bucket = this
                                                        .sink_bucket_input
                                                        .read(cx)
                                                        .value()
                                                        .trim()
                                                        .to_string();
                                                    if label.is_empty() || ep.is_empty() {
                                                        Tone::Error.show(
                                                            this.core
                                                                .i18n()
                                                                .t("cloudSinks.errLabelRequired"),
                                                            cx,
                                                        );
                                                        cx.notify();
                                                        return;
                                                    }
                                                    let now = SystemTime::now()
                                                        .duration_since(UNIX_EPOCH)
                                                        .map(|d| d.as_secs())
                                                        .unwrap_or(0);
                                                    let cfg = match this.sink_kind {
                                                        SinkKindChoice::Webdav => {
                                                            SinkConfig::Webdav(WebdavConfig {
                                                                endpoint: ep,
                                                                base_path: String::new(),
                                                                username: user,
                                                                password: pass,
                                                                insecure: false,
                                                            })
                                                        }
                                                        SinkKindChoice::S3 => {
                                                            SinkConfig::S3(S3Config {
                                                                endpoint: ep,
                                                                region: "auto".to_string(),
                                                                bucket,
                                                                access_key_id: user,
                                                                secret_access_key: pass,
                                                                prefix: String::new(),
                                                                force_path_style: true,
                                                            })
                                                        }
                                                        SinkKindChoice::Sftp => {
                                                            SinkConfig::Sftp(SftpConfig {
                                                                host: ep,
                                                                port: 22,
                                                                username: user,
                                                                password: pass,
                                                                private_key: String::new(),
                                                                base_path: String::new(),
                                                            })
                                                        }
                                                        SinkKindChoice::Ftp => {
                                                            SinkConfig::Ftp(FtpConfig {
                                                                host: ep,
                                                                port: 21,
                                                                username: user,
                                                                password: pass,
                                                                base_path: String::new(),
                                                                secure: false,
                                                                insecure: false,
                                                            })
                                                        }
                                                    };
                                                    let record = UploadSinkRecord {
                                                        id: String::new(),
                                                        label,
                                                        config: cfg,
                                                        post_action: PostUploadAction::Keep,
                                                        move_target: None,
                                                        created_at: now,
                                                        last_used_at: None,
                                                    };
                                                    let rx = run_on_core(
                                                        &this.core,
                                                        |core| async move {
                                                            core.add_upload_sink(record, None).await
                                                        },
                                                    );
                                                    cx.spawn_in(window, async move |this, cx| {
                                                        let res = rx.await;
                                                        let _ =
                                                            this.update_in(cx, |v, window, cx| {
                                                                match res {
                                                                    Ok(Ok(_)) => {
                                                                        v.clear_sink_form(
                                                                            window, cx,
                                                                        );
                                                                        v.show_sink_form = false;
                                                                        v.load_async_metadata(
                                                                            window, cx,
                                                                        );
                                                                    }
                                                                    Ok(Err(e)) => {
                                                                        Tone::Error.show(e, cx);
                                                                        cx.notify();
                                                                    }
                                                                    Err(_) => {}
                                                                }
                                                            });
                                                    })
                                                    .detach();
                                                }))
                                                .child(t.t("cloudSinks.save")),
                                        )
                                        .child(
                                            h_flex()
                                                .id("sink-cancel-btn")
                                                .h(px(30.))
                                                .px(px(12.))
                                                .rounded(px(6.))
                                                .border_1()
                                                .border_color(palette.border_strong)
                                                .items_center()
                                                .cursor_pointer()
                                                .text_size(px(12.))
                                                .text_color(palette.text_2)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.clear_sink_form(window, cx);
                                                    this.show_sink_form = false;
                                                    cx.notify();
                                                }))
                                                .child(t.t("cloudSinks.cancel")),
                                        ),
                                ),
                        );
                    }

                    form_inner = form_inner
                        .child(settings_section(
                            IconName::Cloud,
                            &t.t("cloudSinks.sinks"),
                            rtl,
                            palette,
                            sinks_body,
                        ))
                        .child(settings_section(
                            IconName::SlidersHorizontal,
                            &t.t("cloudSinks.rules"),
                            rtl,
                            palette,
                            div().text_size(px(12.5)).text_color(palette.text_3).child(
                                if self.upload_rules.is_empty() {
                                    t.t("cloudSinks.rulesEmpty")
                                } else {
                                    format!("{} active rule(s)", self.upload_rules.len())
                                },
                            ),
                        ))
                        .child(settings_section(
                            IconName::Activity,
                            &t.t("cloudSinks.recentJobs"),
                            rtl,
                            palette,
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(div().text_size(px(12.5)).text_color(palette.text_3).child(
                                    if self.upload_jobs_count == 0 {
                                        t.t("cloudSinks.noJobs")
                                    } else {
                                        format!("{} job(s)", self.upload_jobs_count)
                                    },
                                ))
                                .when(self.upload_jobs_count > 0, |row| {
                                    row.child(
                                        h_flex()
                                            .id("sink-clear-jobs")
                                            .h(px(26.))
                                            .px(px(10.))
                                            .rounded(px(6.))
                                            .border_1()
                                            .border_color(palette.border_strong)
                                            .items_center()
                                            .cursor_pointer()
                                            .text_size(px(11.5))
                                            .text_color(palette.text_2)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                let rx =
                                                    run_on_core(&this.core, |core| async move {
                                                        core.clear_upload_history().await;
                                                    });
                                                cx.spawn_in(window, async move |this, cx| {
                                                    let _ = rx.await;
                                                    let _ = this.update_in(cx, |v, window, cx| {
                                                        v.load_async_metadata(window, cx);
                                                    });
                                                })
                                                .detach();
                                            }))
                                            .child(t.t("cloudSinks.clearHistory")),
                                    )
                                }),
                        ));
                }
                PrefTab::Sync => {
                    let auth = self.core.auth_snapshot();
                    let auto_sync = self.cfg_bool("cloud-sync-auto", false);
                    let server_url = self.sync_server_input.read(cx).value().to_string();
                    let insecure_http = server_url
                        .trim()
                        .to_ascii_lowercase()
                        .starts_with("http://");
                    let enabled_cats: BTreeSet<String> = self
                        .config
                        .get("cloud-sync-categories")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_else(|| {
                            SYNC_CATEGORY_IDS.iter().map(|s| (*s).to_string()).collect()
                        });

                    let mut cat_grid = h_flex().flex_wrap().gap(px(8.));
                    for &cat_id in SYNC_CATEGORY_IDS {
                        let checked = enabled_cats.contains(cat_id);
                        let cat_owned = cat_id.to_string();
                        let label = t.t(&format!("sync.category-{cat_id}"));
                        cat_grid = cat_grid.child(
                            div().w(px(195.)).child(
                                Checkbox::new(SharedString::from(format!("sync-cat-{cat_id}")))
                                    .checked(checked)
                                    .label(label)
                                    .on_click(cx.listener(move |this, val: &bool, window, cx| {
                                        let mut next: BTreeSet<String> = this
                                            .config
                                            .get("cloud-sync-categories")
                                            .and_then(Value::as_array)
                                            .map(|arr| {
                                                arr.iter()
                                                    .filter_map(|v| v.as_str().map(str::to_string))
                                                    .collect()
                                            })
                                            .unwrap_or_else(|| {
                                                SYNC_CATEGORY_IDS
                                                    .iter()
                                                    .map(|s| (*s).to_string())
                                                    .collect()
                                            });
                                        if *val {
                                            next.insert(cat_owned.clone());
                                        } else {
                                            next.remove(&cat_owned);
                                        }
                                        let arr: Vec<String> = next.into_iter().collect();
                                        if let Some(obj) = this.config.as_object_mut() {
                                            obj.insert("cloud-sync-categories".into(), json!(arr));
                                        }
                                        this.save_patch(
                                            json!({ "cloud-sync-categories": arr }),
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                        );
                    }

                    form_inner = form_inner
                        .child(settings_section(
                            IconName::RefreshCw,
                            &t.t("sync.cloud-sync"),
                            rtl,
                            palette,
                            v_flex()
                                .gap(px(10.))
                                .child(
                                    h_flex()
                                        .p(px(12.))
                                        .rounded(px(8.))
                                        .bg(palette.surface_1)
                                        .border_1()
                                        .border_color(palette.border)
                                        .justify_between()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_size(px(13.))
                                                .text_color(palette.text_1)
                                                .child(
                                                    auth.user
                                                        .as_ref()
                                                        .and_then(|u| {
                                                            u.email
                                                                .clone()
                                                                .or(u.github_username.clone())
                                                        })
                                                        .unwrap_or_else(|| {
                                                            t.t("sync.cloud-sync-login-required")
                                                        }),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .gap(px(8.))
                                                .when(!auth.is_logged_in, |r| {
                                                    r.child(
                                                        h_flex()
                                                            .id("pref-login-btn")
                                                            .h(px(28.))
                                                            .px(px(12.))
                                                            .rounded(px(6.))
                                                            .bg(palette.primary)
                                                            .hover(|s| s.bg(palette.primary_hover))
                                                            .items_center()
                                                            .cursor_pointer()
                                                            .text_size(px(12.))
                                                            .font_medium()
                                                            .text_color(gpui_kit::white())
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    (this.on_open_login)(
                                                                        window, cx,
                                                                    );
                                                                },
                                                            ))
                                                            .child(t.t("sync.login")),
                                                    )
                                                })
                                                .when(auth.is_logged_in, |r| {
                                                    r.child(
                                                        h_flex()
                                                            .id("pref-logout-btn")
                                                            .h(px(28.))
                                                            .px(px(12.))
                                                            .rounded(px(6.))
                                                            .border_1()
                                                            .border_color(palette.border_strong)
                                                            .items_center()
                                                            .cursor_pointer()
                                                            .text_size(px(12.))
                                                            .text_color(palette.text_2)
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    let rx = run_on_core(
                                                                        &this.core,
                                                                        |core| async move {
                                                                            core.logout().await
                                                                        },
                                                                    );
                                                                    cx.spawn_in(
                                                                        window,
                                                                        async move |this, cx| {
                                                                            let _ = rx.await;
                                                                            let _ = this.update(
                                                                                cx,
                                                                                |_, cx| cx.notify(),
                                                                            );
                                                                        },
                                                                    )
                                                                    .detach();
                                                                },
                                                            ))
                                                            .child(t.t("sync.logout")),
                                                    )
                                                }),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .gap(px(8.))
                                        .items_end()
                                        .child(div().flex_1().child(input_row(
                                            &t.t("sync.cloud-sync-server-url"),
                                            &self.sync_server_input,
                                            palette,
                                        )))
                                        .child(
                                            h_flex()
                                                .id("sync-save-url")
                                                .h(px(32.))
                                                .px(px(12.))
                                                .rounded(px(6.))
                                                .border_1()
                                                .border_color(palette.border_strong)
                                                .items_center()
                                                .cursor_pointer()
                                                .text_size(px(12.))
                                                .text_color(palette.text_1)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    let u = this
                                                        .sync_server_input
                                                        .read(cx)
                                                        .value()
                                                        .to_string();
                                                    this.save_patch(
                                                        json!({ "cloud-sync-server-url": u }),
                                                        window,
                                                        cx,
                                                    );
                                                }))
                                                .child(t.t("app.save")),
                                        ),
                                )
                                .when(insecure_http, |col| {
                                    col.child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(palette.warning)
                                            .child(t.t("sync.cloud-sync-server-url-unencrypted")),
                                    )
                                })
                                .child(left_switch_row(
                                    "sw-auto-sync",
                                    &t.t("sync.cloud-sync-auto"),
                                    Some(&t.t("sync.cloud-sync-auto-description")),
                                    auto_sync,
                                    palette,
                                    cx.listener(|this, val: &bool, window, cx| {
                                        this.save_patch(
                                            json!({ "cloud-sync-auto": *val }),
                                            window,
                                            cx,
                                        );
                                    }),
                                )),
                        ))
                        .child(settings_section(
                            IconName::ListChecks,
                            &t.t("sync.cloud-sync-categories"),
                            rtl,
                            palette,
                            v_flex()
                                .gap(px(10.))
                                .child(
                                    h_flex()
                                        .gap(px(8.))
                                        .child(
                                            h_flex()
                                                .id("sync-cat-all")
                                                .h(px(26.))
                                                .px(px(10.))
                                                .rounded(px(6.))
                                                .bg(palette.surface_2)
                                                .items_center()
                                                .cursor_pointer()
                                                .text_size(px(11.5))
                                                .text_color(palette.text_1)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    let all: Vec<&str> = SYNC_CATEGORY_IDS.to_vec();
                                                    this.save_patch(
                                                        json!({ "cloud-sync-categories": all }),
                                                        window,
                                                        cx,
                                                    );
                                                }))
                                                .child(t.t("sync.cloud-sync-select-all")),
                                        )
                                        .child(
                                            h_flex()
                                                .id("sync-cat-none")
                                                .h(px(26.))
                                                .px(px(10.))
                                                .rounded(px(6.))
                                                .bg(palette.surface_2)
                                                .items_center()
                                                .cursor_pointer()
                                                .text_size(px(11.5))
                                                .text_color(palette.text_2)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.save_patch(
                                                        json!({ "cloud-sync-categories": [] }),
                                                        window,
                                                        cx,
                                                    );
                                                }))
                                                .child(t.t("sync.cloud-sync-deselect-all")),
                                        ),
                                )
                                .child(cat_grid),
                        ))
                        .child(settings_section(
                            IconName::Cloud,
                            &t.t("sync.cloud-sync-actions"),
                            rtl,
                            palette,
                            h_flex()
                                .gap(px(8.))
                                .child(
                                    h_flex()
                                        .id("pref-sync-push")
                                        .h(px(30.))
                                        .px(px(14.))
                                        .rounded(px(6.))
                                        .bg(palette.primary)
                                        .items_center()
                                        .gap(px(6.))
                                        .when(self.busy, |el| el.opacity(0.7))
                                        .when(!self.busy, |el| {
                                            el.cursor_pointer()
                                                .hover(|s| s.bg(palette.primary_hover))
                                        })
                                        .text_size(px(12.))
                                        .font_medium()
                                        .text_color(gpui_kit::white())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            if this.busy {
                                                return;
                                            }
                                            this.busy = true;
                                            cx.notify();
                                            let rx = run_on_core(&this.core, |core| async move {
                                                core.sync_now(false).await
                                            });
                                            cx.spawn_in(window, async move |this, cx| {
                                                let res = rx.await;
                                                let _ = this.update(cx, |v, cx| {
                                                    v.busy = false;
                                                    let t = v.core.i18n();
                                                    match res {
                                                        Ok(Ok(_)) => Tone::Success.show(
                                                            t.t("sync.cloud-sync-success"),
                                                            cx,
                                                        ),
                                                        Ok(Err(e)) => Tone::Error.show(e, cx),
                                                        Err(_) => Tone::Error
                                                            .show(t.t("sync.cloud-sync-fail"), cx),
                                                    }
                                                    cx.notify();
                                                });
                                            })
                                            .detach();
                                        }))
                                        .when(self.busy, |el| {
                                            el.child(spinning_icon(
                                                IconName::RefreshCw,
                                                px(12.),
                                                gpui_kit::white(),
                                                "pref-sync-push-spin",
                                                cx,
                                            ))
                                        })
                                        .child(t.t("sync.cloud-sync-push")),
                                )
                                .child(
                                    h_flex()
                                        .id("pref-sync-pull")
                                        .h(px(30.))
                                        .px(px(14.))
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(palette.border_strong)
                                        .items_center()
                                        .cursor_pointer()
                                        .text_size(px(12.))
                                        .font_medium()
                                        .text_color(palette.text_1)
                                        .hover(|s| s.bg(palette.surface_2))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            if this.busy {
                                                return;
                                            }
                                            this.busy = true;
                                            cx.notify();
                                            let rx = run_on_core(&this.core, |core| async move {
                                                core.sync_now(true).await
                                            });
                                            cx.spawn_in(window, async move |this, cx| {
                                                let res = rx.await;
                                                let _ = this.update_in(cx, |v, window, cx| {
                                                    v.busy = false;
                                                    let t = v.core.i18n();
                                                    match res {
                                                        Ok(Ok(_)) => {
                                                            v.reload_inputs_from_config(window, cx);
                                                            apply_risuko_theme(
                                                                &v.config,
                                                                window.appearance(),
                                                                cx,
                                                            );
                                                            (v.on_config_changed)(window, cx);
                                                            Tone::Success.msg(t.t(
                                                                "sync.cloud-sync-restore-success",
                                                            ), cx);
                                                        }
                                                        Ok(Err(e)) => Tone::Error.show(e, cx),
                                                        Err(_) => {}
                                                    }
                                                    cx.notify();
                                                });
                                            })
                                            .detach();
                                        }))
                                        .child(t.t("sync.cloud-sync-pull")),
                                ),
                        ));
                }
            }
        }

        let show_sticky_save =
            !has_search && matches!(self.tab, PrefTab::Basic | PrefTab::Advanced);
        let sticky_save_sample =
            inline_presence("pref-sticky-save", show_sticky_save, 150, 110, window, cx);

        let body_animated = v_flex()
            .id(SharedString::from(format!(
                "pref-scroll-{body_tab:?}-{has_search}"
            )))
            .relative()
            .when(!has_search, |el| el.top(offset).opacity(opacity))
            .flex_1()
            .overflow_y_scroll()
            .child(form_inner)
            .when(!has_search && body_tab != self.tab, |el| {
                el.child(div().absolute().inset_0().occlude())
            });

        v_flex()
            .id("preferences-view")
            .relative()
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(palette.bg)
            .child(mo_enter(
                header,
                "preferences-header",
                EnterPreset::HeaderEnter,
                cx,
            ))
            .child(
                h_flex()
                    .px(side_px)
                    .py(px(8.))
                    .border_b_1()
                    .border_color(palette.border)
                    .child(tab_strip),
            )
            .child(body_animated)
            .when(sticky_save_sample.should_render(), |col| {
                let p = sticky_save_sample.progress.clamp(0.0, 1.0);
                col.child(
                    h_flex()
                        .relative()
                        .top(px((1.0 - p) * 4.0))
                        .opacity(p)
                        .w_full()
                        .px(px(28.))
                        .py(px(12.))
                        .border_t_1()
                        .border_color(palette.border)
                        .bg(palette.bg)
                        .justify_end()
                        .gap(px(8.))
                        .child(
                            h_flex()
                                .id("pref-discard-all")
                                .h(px(32.))
                                .px(px(14.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(palette.border_strong)
                                .items_center()
                                .cursor_pointer()
                                .text_size(px(12.5))
                                .font_medium()
                                .text_color(palette.text_1)
                                .hover(|s| s.bg(palette.surface_2))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.reload_inputs_from_config(window, cx);

                                    cx.notify();
                                }))
                                .child(t.t("preferences.discard")),
                        )
                        .child(
                            h_flex()
                                .id("pref-save-all")
                                .h(px(32.))
                                .px(px(16.))
                                .rounded(px(6.))
                                .bg(palette.primary)
                                .hover(|s| s.bg(palette.primary_hover))
                                .items_center()
                                .cursor_pointer()
                                .text_size(px(12.5))
                                .font_medium()
                                .text_color(gpui_kit::white())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_form_inputs(window, cx);
                                }))
                                .child(t.t("preferences.save")),
                        ),
                )
            })
            .test_support()
    }
}

fn settings_section(
    icon: IconName,
    title: &str,
    rtl: bool,
    palette: RisukoPalette,
    body: impl IntoElement,
) -> impl IntoElement {
    v_flex()
        .gap(px(14.))
        .child(
            h_flex()
                .pb(px(10.))
                .border_b_1()
                .border_color(palette.border)
                .items_center()
                .gap(px(12.))
                .child(
                    h_flex()
                        .w(px(28.))
                        .h(px(28.))
                        .rounded(px(6.))
                        .bg(palette.surface_2)
                        .items_center()
                        .justify_center()
                        .child(Icon::new(icon).size(px(15.)).text_color(palette.text_2)),
                )
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_semibold()
                        .text_color(palette.text_1)
                        .child(title.to_string()),
                ),
        )
        .child(
            div()
                .when(!rtl, |el| el.pl(px(44.)))
                .when(rtl, |el| el.pr(px(44.)))
                .child(body),
        )
}

fn field_label(text: &str, palette: RisukoPalette) -> impl IntoElement {
    div()
        .text_size(px(12.))
        .font_medium()
        .text_color(palette.text_2)
        .child(text.to_string())
}

fn input_row(label: &str, state: &Entity<InputState>, palette: RisukoPalette) -> impl IntoElement {
    v_flex()
        .gap(px(4.))
        .child(field_label(label, palette))
        .child(control_input(state, palette).aria_label(label.to_owned()))
}

fn textarea_row(
    label: &str,
    state: &Entity<TextareaState>,
    palette: RisukoPalette,
) -> impl IntoElement {
    v_flex()
        .gap(px(4.))
        .child(field_label(label, palette))
        .child(
            control_textarea(state, palette)
                .text_size(px(14.))
                .aria_label(label.to_owned()),
        )
}

fn port_with_dice(
    dice_id: &'static str,
    label: &str,
    state: &Entity<InputState>,
    palette: RisukoPalette,
    on_dice: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    v_flex()
        .gap(px(4.))
        .child(field_label(label, palette))
        .child(
            h_flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .flex_1()
                        .child(control_input(state, palette).aria_label(label.to_owned())),
                )
                .child(
                    h_flex()
                        .id(dice_id)
                        .w(px(32.))
                        .h(px(32.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(palette.border_strong)
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_color(palette.text_2)
                        .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                        .on_click(on_dice)
                        .child(Icon::new(IconName::Dices).size(px(14.))),
                ),
        )
}

fn left_switch_row(
    id: impl Into<gpui_kit::ElementId>,
    label: &str,
    desc: Option<&str>,
    checked: bool,
    palette: RisukoPalette,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .min_w_0()
        .py(px(4.))
        .items_start()
        .gap(px(10.))
        .cursor_pointer()
        .on_click(move |_, window, cx| on_change(&!checked, window, cx))
        .child(
            h_flex()
                .mt(px(2.))
                .w(px(16.))
                .h(px(16.))
                .flex_shrink_0()
                .rounded(px(4.))
                .border_1()
                .items_center()
                .justify_center()
                .when(checked, |el| {
                    el.bg(palette.primary).border_color(palette.primary).child(
                        Icon::new(IconName::Check)
                            .size(px(11.))
                            .text_color(gpui_kit::white()),
                    )
                })
                .when(!checked, |el| {
                    el.bg(palette.surface_1).border_color(palette.border_strong)
                }),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_medium()
                        .text_color(palette.text_1)
                        .child(label.to_string()),
                )
                .when_some(desc, |col, d| {
                    col.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(palette.text_3)
                            .child(d.to_string()),
                    )
                }),
        )
        .test_support()
}
