use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use risuko_core::i18n::AVAILABLE_LOCALES;
use risuko_core::preferences::TRACKER_SOURCE_OPTIONS;
use risuko_core::search_index::PreferenceSearchEntry;
use risuko_core::RisukoCore;
use serde_json::{json, Map, Value};

use crate::shell::os_services;
use crate::shell::protocol_handlers::{self, DefaultProtocolClients};

use super::run_on_core;
use super::theme::{apply_risuko_theme, RisukoPalette};
use super::BoxUiAction;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefTab {
    Basic,
    Advanced,
    BitTorrent,
    Usenet,
    CloudSync,
    Lab,
}

impl PrefTab {
    pub fn from_name(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "advanced" => Self::Advanced,
            "bittorrent" | "bt" => Self::BitTorrent,
            "usenet" => Self::Usenet,
            "cloud" | "sync" | "cloud-sync" => Self::CloudSync,
            "lab" => Self::Lab,
            _ => Self::Basic,
        }
    }
}

pub struct PreferencesView {
    core: Arc<RisukoCore>,
    tab: PrefTab,
    config: Value,
    search_input: Entity<InputState>,
    dir_input: Entity<InputState>,
    proxy_input: Entity<InputState>,
    rpc_port_input: Entity<InputState>,
    rpc_secret_input: Entity<InputState>,
    dl_limit_input: Entity<InputState>,
    ul_limit_input: Entity<InputState>,
    max_concurrent_input: Entity<InputState>,
    split_input: Entity<InputState>,
    bt_port_input: Entity<InputState>,
    seed_ratio_input: Entity<InputState>,
    seed_time_input: Entity<InputState>,
    sync_server_input: Entity<InputState>,
    script_cmd_input: Entity<InputState>,
    script_args_input: Entity<InputState>,
    usenet_host_input: Entity<InputState>,
    usenet_port_input: Entity<InputState>,
    usenet_user_input: Entity<InputState>,
    usenet_pass_input: Entity<InputState>,
    protocols: DefaultProtocolClients,
    cookie_browsers: Vec<String>,
    upload_sinks_count: usize,
    status_notice: Option<String>,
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

        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search all settings..."));
        let dir_input = mk("Download directory", "dir", window, cx);
        let proxy_input = mk("http://127.0.0.1:7890", "all-proxy", window, cx);
        let rpc_port_input = mk("16800", "rpc-listen-port", window, cx);
        let rpc_secret_input = mk("RPC secret token", "rpc-secret", window, cx);
        let dl_limit_input = mk("0", "max-overall-download-limit", window, cx);
        let ul_limit_input = mk("0", "max-overall-upload-limit", window, cx);
        let max_concurrent_input = mk("5", "max-concurrent-downloads", window, cx);
        let split_input = mk("16", "split", window, cx);
        let bt_port_input = mk("21301", "listen-port", window, cx);
        let seed_ratio_input = mk("2.0", "seed-ratio", window, cx);
        let seed_time_input = mk("2880", "seed-time", window, cx);
        let sync_server_input = mk("https://api.risuko.app", "sync-server-url", window, cx);
        let script_cmd_input = mk(
            "/path/to/script.sh",
            "completion-script-command",
            window,
            cx,
        );
        let script_args_input = mk("{gid} {path}", "completion-script-args", window, cx);
        let usenet_host_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("news.example.com"));
        let usenet_port_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("563");
            s.set_value("563", window, cx);
            s
        });
        let usenet_user_input = cx.new(|cx| InputState::new(window, cx).placeholder("Username"));
        let usenet_pass_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Password")
                .masked(true)
        });

        let protocols = protocol_handlers::query_default_clients();
        let mut view = Self {
            core,
            tab: PrefTab::Basic,
            config,
            search_input,
            dir_input,
            proxy_input,
            rpc_port_input,
            rpc_secret_input,
            dl_limit_input,
            ul_limit_input,
            max_concurrent_input,
            split_input,
            bt_port_input,
            seed_ratio_input,
            seed_time_input,
            sync_server_input,
            script_cmd_input,
            script_args_input,
            usenet_host_input,
            usenet_port_input,
            usenet_user_input,
            usenet_pass_input,
            protocols,
            cookie_browsers: Vec::new(),
            upload_sinks_count: 0,
            status_notice: None,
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

    fn load_async_metadata(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = run_on_core(&self.core, |core| async move {
            let browsers: Vec<String> = core
                .list_browsers()
                .await
                .into_iter()
                .map(|b| b.name)
                .collect();
            let sinks = core.list_upload_sinks().await.len();
            (browsers, sinks)
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok((browsers, sinks)) = rx.await {
                let _ = this.update(cx, |v, cx| {
                    v.cookie_browsers = browsers;
                    v.upload_sinks_count = sinks;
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

    pub fn save_patch(&mut self, patch: Value, window: &mut Window, cx: &mut Context<Self>) {
        let rx = run_on_core(&self.core, |core| async move {
            core.save_preference(patch, false).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update_in(cx, |v, window, cx| {
                match res {
                    Ok(Ok(_)) => {
                        v.config = v.core.get_config().unwrap_or_else(|_| json!({}));
                        apply_risuko_theme(&v.config, window.appearance(), cx);
                        (v.on_config_changed)(window, cx);
                        v.status_notice = Some("Preferences saved".to_string());
                    }
                    Ok(Err(e)) => v.status_notice = Some(e),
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
            ("all-proxy", self.proxy_input.read(cx).value().to_string()),
            (
                "rpc-listen-port",
                self.rpc_port_input.read(cx).value().to_string(),
            ),
            (
                "rpc-secret",
                self.rpc_secret_input.read(cx).value().to_string(),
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
                "seed-ratio",
                self.seed_ratio_input.read(cx).value().to_string(),
            ),
            (
                "seed-time",
                self.seed_time_input.read(cx).value().to_string(),
            ),
            (
                "sync-server-url",
                self.sync_server_input.read(cx).value().to_string(),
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
            map.insert(k.to_string(), Value::String(val));
        }
        self.save_patch(Value::Object(map), window, cx);
    }

    fn render_theme_switcher(
        &self,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current = self.cfg_str("theme", "auto");
        let cards = [
            ("auto", "Auto", rgb(0x6366f1), rgb(0xf8f9fa)),
            ("light", "Light", rgb(0x4c6ef5), rgb(0xffffff)),
            ("dark", "Dark", rgb(0x5c7cfa), rgb(0x16161a)),
        ];
        let mut row = h_flex().gap_3();
        for (val, lbl, accent, preview_bg) in cards {
            let active = current.eq_ignore_ascii_case(val);
            let val_s = val.to_string();
            row = row.child(
                v_flex()
                    .id(SharedString::from(format!("theme-card-{val}")))
                    .w(px(120.))
                    .p_2p5()
                    .rounded_lg()
                    .cursor_pointer()
                    .bg(palette.surface_1)
                    .border_2()
                    .border_color(if active {
                        palette.primary
                    } else {
                        palette.border
                    })
                    .gap_2()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.save_patch(json!({ "theme": val_s.clone() }), window, cx);
                    }))
                    .child(
                        div()
                            .w_full()
                            .h(px(44.))
                            .rounded_md()
                            .bg(preview_bg)
                            .border_1()
                            .border_color(palette.border)
                            .p_1p5()
                            .child(div().w(px(36.)).h(px(6.)).rounded_full().bg(accent)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(palette.text_1)
                            .child(lbl),
                    ),
            );
        }
        row
    }
}

impl Render for PreferencesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let search_q = self.search_input.read(cx).value().to_string();
        let search_hits: Vec<PreferenceSearchEntry> = if search_q.trim().is_empty() {
            Vec::new()
        } else {
            self.core.search_preferences(&search_q, true)
        };

        let tabs = [
            (PrefTab::Basic, "pref-tab-basic", t.t("preferences.basic")),
            (
                PrefTab::Advanced,
                "pref-tab-advanced",
                t.t("preferences.advanced"),
            ),
            (PrefTab::BitTorrent, "pref-tab-bt", "BitTorrent".to_string()),
            (PrefTab::Usenet, "pref-tab-usenet", "Usenet".to_string()),
            (
                PrefTab::CloudSync,
                "pref-tab-cloud",
                "Cloud & Sync".to_string(),
            ),
            (PrefTab::Lab, "pref-tab-lab", t.t("preferences.lab")),
        ];
        let mut tab_row = h_flex()
            .gap_1()
            .border_b_1()
            .border_color(palette.border)
            .pb_2();
        for (tb, id, lbl) in tabs {
            let active = self.tab == tb;
            tab_row = tab_row.child(
                div()
                    .id(id)
                    .px_3()
                    .py_1p5()
                    .rounded_md()
                    .cursor_pointer()
                    .text_xs()
                    .font_medium()
                    .bg(if active {
                        palette.surface_2
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .text_color(if active {
                        palette.primary
                    } else {
                        palette.text_2
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = tb;
                        cx.notify();
                    }))
                    .child(lbl),
            );
        }

        let mut content = v_flex().gap_4();

        if !search_hits.is_empty() {
            let mut hits_col = v_flex()
                .id("pref-search-results")
                .p_3()
                .rounded_lg()
                .bg(palette.surface_1)
                .border_1()
                .border_color(palette.primary)
                .gap_1p5();
            for hit in search_hits.iter().take(12) {
                let sec = hit.section.clone();
                hits_col = hits_col.child(
                    h_flex()
                        .id(SharedString::from(format!("pref-hit-{}", hit.id)))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.surface_2))
                        .justify_between()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_tab(&sec, cx);
                        }))
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(palette.text_1)
                                .child(hit.label.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.text_2)
                                .child(hit.section.clone()),
                        ),
                );
            }
            content = content.child(hits_col.test_support());
        }

        match self.tab {
            PrefTab::Basic => {
                let current_locale = self.cfg_str("locale", "en-US");
                let current_font = self.cfg_str("font-family", "system");
                let current_size = self.cfg_str("font-size", "medium");

                let mut lang_chips = h_flex().flex_wrap().gap_1();
                for opt in AVAILABLE_LOCALES {
                    let tag = opt.tag;
                    let active = current_locale.eq_ignore_ascii_case(tag);
                    lang_chips = lang_chips.child(
                        div()
                            .id(SharedString::from(format!("lang-{tag}")))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .text_xs()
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
                    ("system", "System"),
                    ("inter", "Inter"),
                    ("jetbrains-mono", "JetBrains Mono"),
                    ("fira-code", "Fira Code"),
                ];
                let mut font_row = h_flex().gap_1p5();
                for (val, lbl) in fonts {
                    let active = current_font == val;
                    font_row = font_row.child(
                        div()
                            .id(SharedString::from(format!("font-{val}")))
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .text_xs()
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
                                this.save_patch(json!({ "font-family": val }), window, cx);
                            }))
                            .child(lbl),
                    );
                }

                let sizes = [
                    ("small", "Small"),
                    ("medium", "Medium"),
                    ("large", "Large"),
                    ("extra-large", "XL"),
                ];
                let mut size_row = h_flex().gap_1p5();
                for (val, lbl) in sizes {
                    let active = current_size == val;
                    size_row = size_row.child(
                        div()
                            .id(SharedString::from(format!("fsize-{val}")))
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .text_xs()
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
                                this.save_patch(json!({ "font-size": val }), window, cx);
                            }))
                            .child(lbl),
                    );
                }

                let autostart_on = os_services::is_autostart_enabled();
                let clip_on = self.cfg_bool("clipboard-watch", true);
                let tray_speed_on = self.cfg_bool("tray-speedometer", false);
                let confirm_exit_on = self.cfg_bool("confirm-exit", false);

                content = content
                    .child(section_box(
                        "Appearance",
                        palette,
                        v_flex()
                            .gap_3()
                            .child(self.render_theme_switcher(palette, cx))
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(label_xs("Font Family", palette))
                                    .child(font_row),
                            )
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(label_xs("Font Size", palette))
                                    .child(size_row),
                            ),
                    ))
                    .child(section_box("Language", palette, lang_chips))
                    .child(section_box(
                        "Download Folder & Startup",
                        palette,
                        v_flex()
                            .gap_3()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(div().flex_1().child(Input::new(&self.dir_input)))
                                    .child(
                                        Button::new("pref-pick-dir")
                                            .small()
                                            .icon(IconName::FolderOpen)
                                            .label("Browse")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                let rx = run_on_core(&this.core, |_| async move {
                                                    os_services::pick_directory(None).await
                                                });
                                                cx.spawn_in(window, async move |this, cx| {
                                                    if let Ok(Some(path)) = rx.await {
                                                        let s = path.to_string_lossy().into_owned();
                                                        let _ =
                                                            this.update_in(cx, |v, window, cx| {
                                                                v.dir_input.update(cx, |i, cx| {
                                                                    i.set_value(
                                                                        s.clone(),
                                                                        window,
                                                                        cx,
                                                                    )
                                                                });
                                                                v.save_patch(
                                                                    json!({ "dir": s }),
                                                                    window,
                                                                    cx,
                                                                );
                                                            });
                                                    }
                                                })
                                                .detach();
                                            })),
                                    ),
                            )
                            .child(toggle_row(
                                "sw-autostart",
                                "Open at login",
                                autostart_on,
                                palette,
                                cx.listener(|this, val: &bool, window, cx| {
                                    let _ = os_services::set_autostart(*val);
                                    this.save_patch(json!({ "open-at-login": *val }), window, cx);
                                }),
                            ))
                            .child(toggle_row(
                                "sw-clip",
                                "Watch clipboard for download links",
                                clip_on,
                                palette,
                                cx.listener(|this, val: &bool, window, cx| {
                                    this.save_patch(json!({ "clipboard-watch": *val }), window, cx);
                                }),
                            ))
                            .child(toggle_row(
                                "sw-tray-speed",
                                "Show tray speedometer",
                                tray_speed_on,
                                palette,
                                cx.listener(|this, val: &bool, window, cx| {
                                    this.save_patch(
                                        json!({ "tray-speedometer": *val }),
                                        window,
                                        cx,
                                    );
                                }),
                            ))
                            .child(toggle_row(
                                "sw-confirm-exit",
                                "Confirm before quitting",
                                confirm_exit_on,
                                palette,
                                cx.listener(|this, val: &bool, window, cx| {
                                    this.save_patch(json!({ "confirm-exit": *val }), window, cx);
                                }),
                            )),
                    ));
            }
            PrefTab::Advanced => {
                let mut proto_rows = v_flex().gap_1p5();
                for (grp, enabled) in &self.protocols.groups {
                    let grp_name = grp.clone();
                    let is_on = *enabled;
                    proto_rows = proto_rows.child(toggle_row(
                        SharedString::from(format!("proto-{grp}")),
                        &format!("Default handler for {grp}://"),
                        is_on,
                        palette,
                        cx.listener(move |this, val: &bool, _, cx| {
                            match protocol_handlers::set_default_client(&grp_name, *val) {
                                Ok(updated) => this.protocols = updated,
                                Err(e) => this.status_notice = Some(e),
                            }
                            cx.notify();
                        }),
                    ));
                }

                let rpc_any_dir = self.cfg_bool("rpc-allow-any-dir", false);
                content = content
                    .child(section_box(
                        "Transfer & Network",
                        palette,
                        v_flex()
                            .gap_2p5()
                            .child(input_row(
                                "Max Concurrent Downloads",
                                &self.max_concurrent_input,
                                palette,
                            ))
                            .child(input_row("Split Connections", &self.split_input, palette))
                            .child(input_row(
                                "Overall Download Limit (bytes/s, 0=unlimited)",
                                &self.dl_limit_input,
                                palette,
                            ))
                            .child(input_row(
                                "Overall Upload Limit (bytes/s, 0=unlimited)",
                                &self.ul_limit_input,
                                palette,
                            ))
                            .child(input_row("Proxy URL", &self.proxy_input, palette)),
                    ))
                    .child(section_box(
                        "JSON-RPC Server",
                        palette,
                        v_flex()
                            .gap_2p5()
                            .child(input_row("RPC Listen Port", &self.rpc_port_input, palette))
                            .child(input_row("RPC Secret", &self.rpc_secret_input, palette))
                            .child(toggle_row(
                                "sw-rpc-any-dir",
                                "Let RPC clients use any local path",
                                rpc_any_dir,
                                palette,
                                cx.listener(|this, val: &bool, window, cx| {
                                    this.save_patch(
                                        json!({ "rpc-allow-any-dir": *val }),
                                        window,
                                        cx,
                                    );
                                }),
                            )),
                    ))
                    .child(section_box("Default Protocol Clients", palette, proto_rows))
                    .child(section_box(
                        "Session & Maintenance",
                        palette,
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("pref-reset-session")
                                    .small()
                                    .label("Reset Session")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let rx = run_on_core(&this.core, |core| async move {
                                            core.reset_session().await
                                        });
                                        cx.spawn_in(window, async move |this, cx| {
                                            let _ = rx.await;
                                            let _ = this.update(cx, |v, cx| {
                                                v.status_notice =
                                                    Some("Session reset complete".to_string());
                                                cx.notify();
                                            });
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("pref-factory-reset")
                                    .danger()
                                    .small()
                                    .label("Factory Reset")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let rx = run_on_core(&this.core, |core| async move {
                                            core.factory_reset().await
                                        });
                                        cx.spawn_in(window, async move |this, cx| {
                                            let _ = rx.await;
                                            let _ = this.update_in(cx, |v, window, cx| {
                                                v.config = v
                                                    .core
                                                    .get_config()
                                                    .unwrap_or_else(|_| json!({}));
                                                apply_risuko_theme(
                                                    &v.config,
                                                    window.appearance(),
                                                    cx,
                                                );
                                                v.status_notice =
                                                    Some("Factory defaults restored".to_string());
                                                cx.notify();
                                            });
                                        })
                                        .detach();
                                    })),
                            ),
                    ));
            }
            PrefTab::BitTorrent => {
                let keep_seeding = self.cfg_bool("keep-seeding", false);
                let enable_dht = self.cfg_bool("enable-dht", true);
                let auto_sync_tr = self.cfg_bool("auto-sync-tracker", true);

                content = content.child(section_box(
                    "BitTorrent & Trackers",
                    palette,
                    v_flex()
                        .gap_2p5()
                        .child(input_row("Listen Port", &self.bt_port_input, palette))
                        .child(input_row("Seed Ratio", &self.seed_ratio_input, palette))
                        .child(input_row(
                            "Seed Time (minutes)",
                            &self.seed_time_input,
                            palette,
                        ))
                        .child(toggle_row(
                            "sw-keep-seeding",
                            "Keep seeding after completion",
                            keep_seeding,
                            palette,
                            cx.listener(|this, val: &bool, window, cx| {
                                this.save_patch(json!({ "keep-seeding": *val }), window, cx);
                            }),
                        ))
                        .child(toggle_row(
                            "sw-enable-dht",
                            "Enable DHT",
                            enable_dht,
                            palette,
                            cx.listener(|this, val: &bool, window, cx| {
                                this.save_patch(json!({ "enable-dht": *val }), window, cx);
                            }),
                        ))
                        .child(toggle_row(
                            "sw-auto-sync-tr",
                            "Auto-sync public tracker list",
                            auto_sync_tr,
                            palette,
                            cx.listener(|this, val: &bool, window, cx| {
                                this.save_patch(json!({ "auto-sync-tracker": *val }), window, cx);
                            }),
                        ))
                        .child(
                            Button::new("pref-sync-trackers")
                                .primary()
                                .small()
                                .loading(self.busy)
                                .icon(IconName::RefreshCw)
                                .label("Sync Trackers Now")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.busy = true;
                                    cx.notify();
                                    let urls: Vec<String> = TRACKER_SOURCE_OPTIONS
                                        .iter()
                                        .take(2)
                                        .map(|o| o.url.to_string())
                                        .collect();
                                    let rx = run_on_core(&this.core, |core| async move {
                                        core.sync_trackers(urls).await
                                    });
                                    cx.spawn_in(window, async move |this, cx| {
                                        let res = rx.await;
                                        let _ = this.update(cx, |v, cx| {
                                            v.busy = false;
                                            match res {
                                                Ok(Ok(merged)) => {
                                                    let cnt = merged
                                                        .split(',')
                                                        .filter(|s| !s.is_empty())
                                                        .count();
                                                    v.status_notice =
                                                        Some(format!("Synced {cnt} trackers"));
                                                }
                                                Ok(Err(e)) => v.status_notice = Some(e),
                                                Err(_) => {}
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .detach();
                                })),
                        ),
                ));
            }
            PrefTab::Usenet => {
                content = content.child(section_box(
                    "Usenet Provider Test & Configuration",
                    palette,
                    v_flex()
                        .gap_2p5()
                        .child(input_row("NNTP Host", &self.usenet_host_input, palette))
                        .child(input_row(
                            "Port (563 TLS / 119 plain)",
                            &self.usenet_port_input,
                            palette,
                        ))
                        .child(input_row("Username", &self.usenet_user_input, palette))
                        .child(input_row("Password", &self.usenet_pass_input, palette))
                        .child(
                            Button::new("pref-test-usenet")
                                .primary()
                                .small()
                                .loading(self.busy)
                                .label("Test NNTP Connection")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let host = this.usenet_host_input.read(cx).value().to_string();
                                    let port: u16 = this
                                        .usenet_port_input
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse()
                                        .unwrap_or(563);
                                    let user = this.usenet_user_input.read(cx).value().to_string();
                                    let pass = this.usenet_pass_input.read(cx).value().to_string();
                                    if host.trim().is_empty() {
                                        this.status_notice =
                                            Some("Enter NNTP host first".to_string());
                                        cx.notify();
                                        return;
                                    }
                                    this.busy = true;
                                    cx.notify();
                                    let profile =
                                        risuko_core::engine::usenet::UsenetProviderProfile {
                                            id: "test".to_string(),
                                            name: host.clone(),
                                            host,
                                            port,
                                            security_mode: if port == 563 || port == 443 {
                                                "implicit-tls".to_string()
                                            } else {
                                                "starttls".to_string()
                                            },
                                            enabled: true,
                                            priority: 0,
                                            max_connections: 4,
                                            allow_plain: port == 119,
                                            deleted_at: None,
                                            updated_at: None,
                                        };
                                    let _ = this.core.usenet_save_credentials(
                                        "test",
                                        (!user.is_empty()).then_some(user),
                                        (!pass.is_empty()).then_some(pass),
                                    );
                                    let rx = run_on_core(&this.core, |core| async move {
                                        let res = core.usenet_test_profile(profile).await;
                                        let _ = core.usenet_remove_credentials("test");
                                        res
                                    });
                                    cx.spawn_in(window, async move |this, cx| {
                                        let res = rx.await;
                                        let _ = this.update(cx, |v, cx| {
                                            v.busy = false;
                                            match res {
                                                Ok(Ok(msg)) => v.status_notice = Some(msg),
                                                Ok(Err(e)) => v.status_notice = Some(e),
                                                Err(_) => {}
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .detach();
                                })),
                        ),
                ));
            }
            PrefTab::CloudSync => {
                let auth = self.core.auth_snapshot();
                let auto_sync = self.cfg_bool("sync-enabled", false);

                content = content
                    .child(section_box(
                        "Risuko Account & Cloud Sync",
                        palette,
                        v_flex()
                            .gap_2p5()
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(palette.text_1)
                                            .child(
                                                auth.user
                                                    .as_ref()
                                                    .and_then(|u| {
                                                        u.email.clone().or(u.github_username.clone())
                                                    })
                                                    .unwrap_or_else(|| "Not signed in".to_string()),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .child(
                                                Button::new("pref-login-btn")
                                                    .primary()
                                                    .small()
                                                    .label(if auth.is_logged_in {
                                                        "Account"
                                                    } else {
                                                        "Sign In"
                                                    })
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        (this.on_open_login)(window, cx);
                                                    })),
                                            )
                                            .when(auth.is_logged_in, |row| {
                                                row.child(
                                                    Button::new("pref-sync-now")
                                                        .small()
                                                        .loading(self.busy)
                                                        .icon(IconName::RefreshCw)
                                                        .label("Sync Now")
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.busy = true;
                                                            cx.notify();
                                                            let rx = run_on_core(&this.core, |core| async move {
                                                                core.sync_now(false).await
                                                            });
                                                            cx.spawn_in(window, async move |this, cx| {
                                                                let res = rx.await;
                                                                let _ = this.update(cx, |v, cx| {
                                                                    v.busy = false;
                                                                    match res {
                                                                        Ok(Ok(rep)) => {
                                                                            v.status_notice = Some(format!(
                                                                                "Synced: pushed {}, pulled {}",
                                                                                rep.pushed.len(),
                                                                                rep.pulled.len()
                                                                            ));
                                                                        }
                                                                        Ok(Err(e)) => v.status_notice = Some(e),
                                                                        Err(_) => {}
                                                                    }
                                                                    cx.notify();
                                                                });
                                                            })
                                                            .detach();
                                                        })),
                                                )
                                            }),
                                    ),
                            )
                            .child(input_row("Sync Server URL", &self.sync_server_input, palette))
                            .child(toggle_row(
                                "sw-auto-sync",
                                "Enable automatic cloud sync",
                                auto_sync,
                                palette,
                                cx.listener(|this, val: &bool, window, cx| {
                                    this.save_patch(json!({ "sync-enabled": *val }), window, cx);
                                }),
                            )),
                    ))
                    .child(section_box(
                        "Cloud Upload Sinks",
                        palette,
                        div()
                            .text_xs()
                            .text_color(palette.text_2)
                            .child(format!(
                                "{} configured upload sink(s) ready for completed downloads",
                                self.upload_sinks_count
                            )),
                    ));
            }
            PrefTab::Lab => {
                let mut browsers_row = h_flex().gap_1p5().flex_wrap();
                for b in &self.cookie_browsers {
                    let b_name = b.clone();
                    browsers_row = browsers_row.child(
                        Button::new(SharedString::from(format!("imp-cookie-{b_name}")))
                            .small()
                            .label(format!("Import {b_name}"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let browser = b_name.clone();
                                let rx = run_on_core(&this.core, |core| async move {
                                    core.import_browser_cookies(
                                        &browser,
                                        "https://risuko.app",
                                        true,
                                        None,
                                    )
                                    .await
                                });
                                cx.spawn_in(window, async move |this, cx| {
                                    let res = rx.await;
                                    let _ = this.update(cx, |v, cx| {
                                        match res {
                                            Ok(Ok(summary)) => {
                                                v.status_notice = Some(format!(
                                                    "Imported {} cookies for {}",
                                                    summary.count, summary.host
                                                ));
                                            }
                                            Ok(Err(e)) => v.status_notice = Some(e),
                                            Err(_) => {}
                                        }
                                        cx.notify();
                                    });
                                })
                                .detach();
                            })),
                    );
                }
                if self.cookie_browsers.is_empty() {
                    browsers_row = browsers_row.child(
                        div()
                            .text_xs()
                            .text_color(palette.text_2)
                            .child("No supported browsers detected"),
                    );
                }

                content = content
                    .child(section_box("Browser Cookie Import", palette, browsers_row))
                    .child(section_box(
                        "Completion Script",
                        palette,
                        v_flex()
                            .gap_2()
                            .child(input_row("Command", &self.script_cmd_input, palette))
                            .child(input_row("Arguments", &self.script_args_input, palette)),
                    ));
            }
        }

        v_flex()
            .id("preferences-view")
            .flex_1()
            .h_full()
            .p_5()
            .gap_4()
            .bg(palette.bg)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child(t.t("app.preferences")),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .id("pref-search-input")
                                    .w(px(240.))
                                    .child(Input::new(&self.search_input).cleanable(true))
                                    .test_support(),
                            )
                            .child(
                                Button::new("pref-save-all")
                                    .primary()
                                    .small()
                                    .label(t.t("preferences.save"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save_form_inputs(window, cx);
                                    })),
                            ),
                    ),
            )
            .child(tab_row)
            .when_some(self.status_notice.clone(), |col, msg| {
                col.child(div().text_xs().text_color(palette.primary).child(msg))
            })
            .child(
                v_flex()
                    .id("pref-scroll-body")
                    .flex_1()
                    .overflow_y_scroll()
                    .child(content),
            )
            .test_support()
    }
}

fn section_box(title: &str, palette: RisukoPalette, body: impl IntoElement) -> impl IntoElement {
    v_flex()
        .p_4()
        .rounded_lg()
        .bg(palette.surface_1)
        .border_1()
        .border_color(palette.border)
        .gap_3()
        .child(
            div()
                .text_sm()
                .font_semibold()
                .text_color(palette.text_1)
                .child(title.to_string()),
        )
        .child(body)
}

fn label_xs(text: &str, palette: RisukoPalette) -> impl IntoElement {
    div()
        .text_xs()
        .text_color(palette.text_2)
        .child(text.to_string())
}

fn input_row(label: &str, state: &Entity<InputState>, palette: RisukoPalette) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(label_xs(label, palette))
        .child(Input::new(state))
}

fn toggle_row(
    id: impl Into<gpui_kit::ElementId>,
    label: &str,
    checked: bool,
    palette: RisukoPalette,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .justify_between()
        .items_center()
        .child(
            div()
                .text_sm()
                .text_color(palette.text_1)
                .child(label.to_string()),
        )
        .child(Switch::new(id).checked(checked).on_change(on_change))
}
