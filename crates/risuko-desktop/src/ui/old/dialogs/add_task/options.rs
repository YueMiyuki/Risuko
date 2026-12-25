use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::motion::MotionReveal;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Enter as InputEnter, InputState, TextareaState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Icon, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, Anchor, AnyElement, App, AppContext as _, Context, Div, Entity,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::cookie_ops::BrowserInfo;
use risuko_core::i18n::I18n;
use risuko_core::utils::saved_login::SavedLogin;
use risuko_core::RisukoCore;
use serde_json::{Map, Value};

use crate::ui::dialogs::cloudflare::cookie_import_error_key;
use crate::ui::dialogs::date_time_picker::{ClearPolicy, DateTimePicker, PastPolicy};
use crate::ui::dialogs::history_dir::render_history_dir_popover;
use crate::ui::model::DesktopConfig;
use crate::ui::motion::{inline_presence, rtl_icon};
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, RisukoPalette};
use crate::ui::toast::{self, spawn_core, spawn_core_result};
use crate::ui::widgets::{field_box, narrow_control, IconBtn};
use crate::ui::{
    control_input, control_textarea, header_value, input_is_composing, prompt_directory,
};

use super::AddTaskView;

const PROXY_DOCS_URL: &str = "https://risuko.app/docs/guides/proxy";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserLoadState {
    Idle,
    Loading,
    Loaded,
}

pub struct SharedInputs {
    pub dir: Entity<InputState>,
    pub out: Entity<InputState>,
    pub split: Entity<InputState>,
    pub ua: Entity<TextareaState>,
    pub auth: Entity<TextareaState>,
    pub referer: Entity<TextareaState>,
    pub cookie: Entity<TextareaState>,
    pub proxy: Entity<InputState>,
    pub start_at: Entity<DateTimePicker>,
    pub script_override: bool,
    pub script_command: Entity<InputState>,
    pub script_args: Entity<InputState>,
    pub script_timeout_ms: Entity<InputState>,
    pub ftp_user: String,
    pub ftp_passwd: String,
    pub sftp_private_key: String,
    pub sftp_passphrase: String,
    pub browsers: Vec<BrowserInfo>,
    pub browser_load: BrowserLoadState,
    pub importing_browser: Option<String>,
}

impl SharedInputs {
    pub fn new(
        core: &std::sync::Arc<RisukoCore>,
        cfg: &DesktopConfig,
        t: &I18n,
        window: &mut Window,
        cx: &mut Context<AddTaskView>,
    ) -> Self {
        let raw_cfg = core.get_config().unwrap_or(Value::Null);
        let cfg_str = |k: &str| {
            raw_cfg
                .get(k)
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_default()
        };
        let mk = |ph: String, init: &str, w: &mut Window, cx: &mut App| {
            let init = init.to_string();
            cx.new(move |cx| {
                let mut s = InputState::new(w, cx).placeholder(ph);
                if !init.is_empty() {
                    s.set_value(init, w, cx);
                }
                s
            })
        };
        let mk_area = |ph: String, init: &str, w: &mut Window, cx: &mut App| {
            let init = init.to_string();
            cx.new(move |cx| {
                let mut s = TextareaState::new(w, cx).rows(2).placeholder(ph);
                if !init.is_empty() {
                    s.set_value(init, w, cx);
                }
                s
            })
        };
        let weak = cx.weak_entity();
        let sched_ph = t.t("task.schedule-start-at-placeholder");
        let start_at = cx.new(|_| {
            DateTimePicker::new(
                core.clone(),
                "add-task-start-at",
                sched_ph,
                None,
                PastPolicy::Disallow,
                ClearPolicy::Clearable,
            )
            .on_change(move |_, _, cx| {
                let _ = weak.update(cx, |_, cx| cx.notify());
            })
        });
        Self {
            dir: mk(t.t("task.task-dir"), &cfg.dir, window, cx),
            out: mk(t.t("task.task-out-tips"), "", window, cx),
            split: mk("16".into(), &cfg.split, window, cx),
            ua: mk_area(
                t.t("task.task-user-agent"),
                &cfg_str("user-agent"),
                window,
                cx,
            ),
            auth: mk_area(t.t("task.task-authorization"), "", window, cx),
            referer: mk_area(t.t("task.task-referer"), &cfg_str("referer"), window, cx),
            cookie: mk_area(t.t("task.task-cookie"), &cfg_str("cookie"), window, cx),
            proxy: mk(t.t("task.task-proxy-placeholder"), "", window, cx),
            start_at,
            script_override: false,
            script_command: mk(
                t.t("preferences.completion-script-command-placeholder"),
                "",
                window,
                cx,
            ),
            script_args: mk(
                t.t("preferences.completion-script-args-placeholder"),
                "",
                window,
                cx,
            ),
            script_timeout_ms: mk("30000".into(), "30000", window, cx),
            ftp_user: cfg_str("ftp-user"),
            ftp_passwd: cfg_str("ftp-passwd"),
            sftp_private_key: cfg_str("sftp-private-key"),
            sftp_passphrase: cfg_str("sftp-private-key-passphrase"),
            browsers: Vec::new(),
            browser_load: BrowserLoadState::Idle,
            importing_browser: None,
        }
    }

    pub fn completion_script_pair(&self, cx: &App) -> Option<(String, String)> {
        if !self.script_override {
            return None;
        }
        let cmd = self.script_command.read(cx).value().trim().to_string();
        if cmd.is_empty() {
            return None;
        }
        let args = self.script_args.read(cx).value().to_string();
        Some((cmd, args))
    }

    pub fn build_options(&self, include_schedule: bool, cx: &App) -> Map<String, Value> {
        let mut opts = Map::new();
        for (k, ent) in [("dir", &self.dir), ("all-proxy", &self.proxy)] {
            let val = ent.read(cx).value().trim().to_string();
            if !val.is_empty() {
                opts.insert(k.to_string(), Value::String(val));
            }
        }
        let split_raw = self.split.read(cx).value().trim().to_string();
        if let Ok(n) = split_raw.parse::<u64>() {
            opts.insert("split".into(), Value::String(n.clamp(1, 128).to_string()));
        }
        for (k, ent) in [("user-agent", &self.ua), ("referer", &self.referer)] {
            let val = header_value(&ent.read(cx).value());
            if !val.is_empty() {
                opts.insert(k.to_string(), Value::String(val));
            }
        }
        let mut headers = Vec::new();
        for (k, ent) in [("Cookie", &self.cookie), ("Authorization", &self.auth)] {
            let val = header_value(&ent.read(cx).value());
            if !val.is_empty() {
                headers.push(Value::String(format!("{k}: {val}")));
            }
        }
        if !headers.is_empty() {
            opts.insert("header".into(), Value::Array(headers));
        }
        for (k, val) in [
            ("ftp-user", &self.ftp_user),
            ("ftp-passwd", &self.ftp_passwd),
            ("sftp-private-key", &self.sftp_private_key),
            ("sftp-private-key-passphrase", &self.sftp_passphrase),
        ] {
            if !val.is_empty() {
                opts.insert(k.to_string(), Value::String(val.clone()));
            }
        }
        if self.script_override {
            if let Some((cmd, args)) = self.completion_script_pair(cx) {
                let timeout = self
                    .script_timeout_ms
                    .read(cx)
                    .value()
                    .trim()
                    .parse::<u64>()
                    .ok()
                    .filter(|&v| v >= 1000)
                    .unwrap_or(30_000)
                    .clamp(1000, 300_000);
                opts.insert(
                    "risuko-completion-script-command".into(),
                    Value::String(cmd),
                );
                opts.insert("risuko-completion-script-args".into(), Value::String(args));
                opts.insert(
                    "risuko-completion-script-timeout-ms".into(),
                    Value::Number(timeout.into()),
                );
            } else {
                opts.insert(
                    "risuko-completion-script-enabled".into(),
                    Value::Bool(false),
                );
            }
        }
        if include_schedule {
            if let Some(ts) = self.start_at.read(cx).value().filter(|&v| v > 0) {
                opts.insert("risuko-start-at".into(), Value::Number(ts.into()));
            }
        }
        opts
    }
}

pub fn load_cookie_picker_browsers(
    view: &mut AddTaskView,
    window: &mut Window,
    cx: &mut Context<AddTaskView>,
) {
    if view.shared.browser_load != BrowserLoadState::Idle {
        return;
    }
    view.shared.browser_load = BrowserLoadState::Loading;
    cx.notify();
    spawn_core(
        &view.core,
        |c| async move { c.list_browsers().await },
        window,
        cx,
        |v, res, _, cx| {
            match res {
                Ok(list) => {
                    v.shared.browsers = list;
                    v.shared.browser_load = BrowserLoadState::Loaded;
                }
                Err(_) => {
                    v.shared.browser_load = BrowserLoadState::Idle;
                }
            }
            cx.notify();
        },
    );
}

pub fn import_browser_cookie_for_add(
    view: &mut AddTaskView,
    browser_id: String,
    browser_name: String,
    url: String,
    window: &mut Window,
    cx: &mut Context<AddTaskView>,
) {
    if view.shared.importing_browser.is_some() {
        return;
    }
    if url.trim().is_empty() {
        toast::error(
            view.core.i18n().t("task.new-task-uris-required"),
            window,
            cx,
        );
        return;
    }
    view.shared.importing_browser = Some(browser_id.clone());
    cx.notify();
    spawn_core_result(
        &view.core,
        move |c| async move {
            c.import_browser_cookies(&browser_id, &url, true, None)
                .await
        },
        window,
        cx,
        move |v, res, w, cx| {
            v.shared.importing_browser = None;
            let t = v.core.i18n();
            match res {
                Ok(imp) => {
                    if !imp.user_agent.is_empty() && v.shared.ua.read(cx).value().trim().is_empty()
                    {
                        let ua = imp.user_agent.clone();
                        v.shared.ua.update(cx, |s, cx| s.set_value(ua, w, cx));
                    }
                    let mut msg = t.t_args(
                        "task.task-cookie-import-success",
                        &[
                            ("count", &imp.count.to_string()),
                            ("browser", &browser_name),
                        ],
                    );
                    if !imp.cookie_names.is_empty() {
                        msg.push('\n');
                        msg.push_str(&imp.cookie_names.join(", "));
                    }
                    toast::success(msg, w, cx);
                }
                Err(e) => {
                    let key = cookie_import_error_key(&e);
                    toast::error(t.t_args(key, &[("error", &e)]), w, cx);
                }
            }
            cx.notify();
        },
    );
}

fn render_cookie_picker_popover(
    view: &AddTaskView,
    cookie_url: Option<String>,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> AnyElement {
    let disabled = cookie_url.is_none() || view.busy;
    let trigger = Button::new("add-cookie-picker-btn")
        .ghost()
        .xsmall()
        .icon(Icon::new(IconName::Globe).size(px(12.)))
        .label(t.t("task.task-cookie-import"))
        .disabled(disabled);
    let weak_open = cx.weak_entity();
    let weak_pick = cx.weak_entity();
    let browsers = view.shared.browsers.clone();
    let load_state = view.shared.browser_load;
    let importing = view.shared.importing_browser.clone();
    let t_clone = t.clone();

    Popover::new("add-cookie-picker")
        .anchor(Anchor::TopLeft)
        .on_open_change(move |open: &bool, w, cx| {
            if *open {
                let _ = weak_open.update(cx, |this, cx| load_cookie_picker_browsers(this, w, cx));
            }
        })
        .trigger(trigger)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            if load_state != BrowserLoadState::Loaded {
                return v_flex()
                    .w(px(260.))
                    .px(inset::CONTROL)
                    .py(inset::CONTROL)
                    .text_size(sp(11.5))
                    .text_color(palette.text_3)
                    .child(t_clone.t("stats.loading"));
            }
            if browsers.is_empty() {
                return v_flex()
                    .w(px(260.))
                    .px(inset::CONTROL)
                    .py(inset::CONTROL)
                    .text_size(sp(11.5))
                    .text_color(palette.text_3)
                    .child(paragraph(t_clone.t("task.task-cookie-import-no-browsers")));
            }
            let mut list = v_flex().w(px(260.)).gap(gap::BOUND);
            for b in &browsers {
                let bid = b.id.clone();
                let bname = b.name.clone();
                let locked = !b.available || importing.is_some();
                let suffix = if !b.available {
                    Some("n/a")
                } else if importing.as_deref() == Some(b.id.as_str()) {
                    Some("...")
                } else {
                    None
                };
                let url = cookie_url.clone().unwrap_or_default();
                let weak = weak_pick.clone();
                let pop_c = pop.clone();
                list = list.child(
                    h_flex()
                        .id(SharedString::from(format!("add-ck-b-{}", b.id)))
                        .flex_row_dir(cx)
                        .items_center()
                        .justify_between()
                        .px(inset::CONTROL)
                        .py(inset::CHIP)
                        .rounded(px(5.))
                        .text_size(sp(11.5))
                        .text_color(palette.text_1)
                        .when(locked, |el| el.opacity(0.5))
                        .when(!locked, |el| {
                            el.cursor_pointer()
                                .hover(|s| s.bg(palette.surface_2))
                                .on_click(move |_, w, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        import_browser_cookie_for_add(
                                            this,
                                            bid.clone(),
                                            bname.clone(),
                                            url.clone(),
                                            w,
                                            cx,
                                        );
                                    });
                                    pop_c.update(cx, |s, cx| s.dismiss(w, cx));
                                })
                        })
                        .child(div().flex_1().truncate().child(b.name.clone()))
                        .when_some(suffix, |el, s| {
                            el.child(div().text_size(sp(10.)).text_color(palette.text_3).child(s))
                        }),
                );
            }
            list
        })
        .into_any_element()
}

pub fn render_saved_login_bar(
    offers: &[SavedLogin],
    active: &str,
    busy: bool,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    let mut chips = h_flex().flex_row_dir(cx).flex_wrap().gap(gap::BOUND);
    let none_active = active.is_empty();
    chips = chips.child(
        div()
            .id("add-slogin-none")
            .px(inset::CONTROL)
            .py(inset::CHIP)
            .rounded(px(5.))
            .border_1()
            .border_color(if none_active {
                palette.primary
            } else {
                palette.border
            })
            .bg(if none_active {
                palette.primary_soft
            } else {
                palette.bg
            })
            .text_size(sp(11.))
            .text_color(palette.text_1)
            .when(!busy, |el| {
                el.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                    this.saved_login.clear();
                    cx.notify();
                }))
            })
            .child(t.t("task.saved-login-none")),
    );
    for login in offers {
        let is_active = active == login.id;
        let lid = login.id.clone();
        chips = chips.child(
            div()
                .id(SharedString::from(format!("add-slogin-{}", login.id)))
                .px(inset::CONTROL)
                .py(inset::CHIP)
                .rounded(px(5.))
                .border_1()
                .border_color(if is_active {
                    palette.primary
                } else {
                    palette.border
                })
                .bg(if is_active {
                    palette.primary_soft
                } else {
                    palette.bg
                })
                .text_size(sp(11.))
                .text_color(palette.text_1)
                .when(!busy, |el| {
                    el.cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.saved_login = lid.clone();
                            cx.notify();
                        }))
                })
                .child(format!("{} · {}", login.label, login.account)),
        );
    }

    h_flex()
        .flex_row_dir(cx)
        .items_center()
        .gap(gap::PEER)
        .px(inset::WELL)
        .py(inset::CONTROL)
        .rounded(px(6.))
        .border_1()
        .border_color(palette.border)
        .child(
            Icon::new(IconName::KeyRound)
                .size(px(13.))
                .text_color(palette.text_3),
        )
        .child(
            div()
                .text_size(sp(11.))
                .text_color(palette.text_3)
                .child(t.t("task.saved-login")),
        )
        .child(div().flex_1().min_w_0().child(chips))
}

pub fn render_shared_options(
    view: &AddTaskView,
    t: &I18n,
    palette: RisukoPalette,
    window: &mut Window,
    cx: &mut Context<AddTaskView>,
) -> Div {
    let adv_sample = inline_presence("add-adv-panel", view.show_advanced, 220, 180, window, cx);
    let weak_sel = cx.weak_entity();
    let weak_chg = cx.weak_entity();
    let history_btn = render_history_dir_popover(
        "add-task-dir-hist",
        view.core.clone(),
        palette,
        Rc::new(move |dir, w, cx| {
            let _ = weak_sel.update(cx, |this, cx| {
                this.shared.dir.update(cx, |s, cx| s.set_value(dir, w, cx));
                cx.notify();
            });
        }),
        Rc::new(move |_, cx| {
            let _ = weak_chg.update(cx, |_, cx| cx.notify());
        }),
    );

    v_flex()
        .w_full()
        .gap(gap::PEER)
        .pt(gap::PEER)
        .border_t_1()
        .border_color(palette.border)
        .child(field_box(
            t.t("task.task-out"),
            div()
                .w_full()
                .on_action(cx.listener(|this, ev: &InputEnter, w, cx| {
                    if ev.secondary && !ev.shift && !input_is_composing(w, cx) {
                        cx.stop_propagation();
                        this.submit(w, cx);
                    }
                }))
                .child(control_input(&view.shared.out, palette, cx).disabled(view.busy)),
            palette,
        ))
        .child(
            h_flex()
                .flex_row_dir(cx)
                .w_full()
                .items_start()
                .gap(gap::PEER)
                .child(
                    div().flex_1().min_w_0().child(field_box(
                        t.t("task.task-dir"),
                        h_flex()
                            .flex_row_dir(cx)
                            .items_center()
                            .gap(gap::BOUND)
                            .child(history_btn)
                            .child(
                                div().flex_1().min_w_0().child(
                                    control_input(&view.shared.dir, palette, cx).readonly(true),
                                ),
                            )
                            .child(
                                IconBtn::new("add-browse-dir", IconName::FolderOpen)
                                    .input_addon()
                                    .tooltip(t.t("app.browse"))
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        let rx = prompt_directory(cx);
                                        let core = this.core.clone();
                                        cx.spawn_in(w, async move |ent, cx| {
                                            if let Ok(Ok(Some(paths))) = rx.await {
                                                if let Some(p) = paths.into_iter().next() {
                                                    let s = p.to_string_lossy().into_owned();
                                                    let s_rec = s.clone();
                                                    crate::ui::spawn_on_core(
                                                        &core,
                                                        move |c| async move {
                                                            let _ = c
                                                                .record_history_directory(&s_rec)
                                                                .await;
                                                        },
                                                    );
                                                    let _ = ent.update_in(cx, |v, w, cx| {
                                                        v.shared.dir.update(cx, |st, cx| {
                                                            st.set_value(s, w, cx);
                                                        });
                                                    });
                                                }
                                            }
                                        })
                                        .detach();
                                    }))
                                    .render(palette),
                            ),
                        palette,
                    )),
                )
                .child(div().w(px(88.)).flex_shrink_0().child(field_box(
                    t.t("task.task-split"),
                    control_input(&view.shared.split, palette, cx).disabled(view.busy),
                    palette,
                ))),
        )
        .when(adv_sample.should_render(), |col| {
            let p = adv_sample.progress.clamp(0.0, 1.0);
            col.child(MotionReveal::new(
                "add-adv-reveal",
                p,
                render_advanced_options(view, p, t, palette, cx).into_any_element(),
            ))
        })
}

fn render_advanced_options(
    view: &AddTaskView,
    opacity: f32,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    let cookie_url = view.cookie_picker_url(cx);
    let show_schedule = view.show_schedule_field(cx);
    let show_torrent_hint =
        view.shared.start_at.read(cx).value().is_some() && view.has_torrent_queue_item();
    v_flex()
        .w_full()
        .gap(gap::PEER)
        .pt(gap::PEER)
        .border_t_1()
        .border_color(palette.border)
        .opacity(opacity)
        .on_action(cx.listener(|this, ev: &InputEnter, w, cx| {
            if ev.secondary && !ev.shift && !input_is_composing(w, cx) {
                cx.stop_propagation();
                this.submit(w, cx);
            }
        }))
        .child(field_box(
            t.t("task.task-user-agent"),
            control_textarea(&view.shared.ua, palette),
            palette,
        ))
        .child(field_box(
            t.t("task.task-authorization"),
            control_textarea(&view.shared.auth, palette),
            palette,
        ))
        .child(field_box(
            t.t("task.task-referer"),
            control_textarea(&view.shared.referer, palette),
            palette,
        ))
        .child(
            v_flex()
                .gap(gap::BOUND)
                .child(
                    h_flex()
                        .flex_row_dir(cx)
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(sp(11.5))
                                .font_medium()
                                .text_color(palette.text_2)
                                .child(t.t("task.task-cookie")),
                        )
                        .child(render_cookie_picker_popover(
                            view, cookie_url, t, palette, cx,
                        )),
                )
                .child(control_textarea(&view.shared.cookie, palette)),
        )
        .child(render_proxy_field(view, t, palette, cx))
        .child(
            Checkbox::new("add-jump-dl")
                .checked(view.jump_to_downloading)
                .label(t.t("task.navigate-to-downloading"))
                .on_click(cx.listener(|this, v: &bool, _, cx| {
                    this.jump_to_downloading = *v;
                    cx.notify();
                })),
        )
        .when(show_schedule, |col| {
            col.child(
                v_flex()
                    .gap(gap::BOUND)
                    .child(
                        div()
                            .text_size(sp(11.5))
                            .font_medium()
                            .text_color(palette.text_2)
                            .child(t.t("task.schedule-start-at")),
                    )
                    .child(view.shared.start_at.clone())
                    .when(show_torrent_hint, |inner| {
                        inner.child(
                            div()
                                .text_size(sp(11.))
                                .text_color(palette.text_3)
                                .child(t.t("task.schedule-torrent-ignored")),
                        )
                    }),
            )
        })
        .child(render_script_override(view, t, palette, cx))
}

fn render_proxy_field(
    view: &AddTaskView,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    v_flex()
        .gap(gap::BOUND)
        .child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::PEER)
                .child(
                    div()
                        .text_size(sp(11.5))
                        .font_medium()
                        .text_color(palette.text_2)
                        .child(t.t("task.task-proxy")),
                )
                .child(
                    h_flex()
                        .id("add-proxy-docs")
                        .flex_row_dir(cx)
                        .items_center()
                        .gap(gap::BOUND)
                        .cursor_pointer()
                        .text_size(sp(10.5))
                        .text_color(palette.primary)
                        .on_click(cx.listener(|this, _, w, cx| {
                            toast::open_url(PROXY_DOCS_URL, &this.core.i18n(), w, cx);
                        }))
                        .child(t.t("preferences.proxy-tips"))
                        .child(rtl_icon(IconName::ExternalLink, t.is_rtl()).size(px(10.))),
                ),
        )
        .child(control_input(&view.shared.proxy, palette, cx))
}

fn render_script_override(
    view: &AddTaskView,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    v_flex()
        .gap(gap::PEER)
        .child(
            Checkbox::new("add-script-override")
                .checked(view.shared.script_override)
                .label(t.t("task.completion-script-override"))
                .on_click(cx.listener(|this, v: &bool, _, cx| {
                    this.shared.script_override = *v;
                    cx.notify();
                })),
        )
        .when(view.shared.script_override, |col| {
            col.child(field_box(
                t.t("preferences.completion-script-command"),
                control_input(&view.shared.script_command, palette, cx),
                palette,
            ))
            .child(field_box(
                t.t("preferences.completion-script-args"),
                control_input(&view.shared.script_args, palette, cx),
                palette,
            ))
            .child(narrow_control(
                px(180.),
                field_box(
                    t.t("preferences.completion-script-timeout"),
                    control_input(&view.shared.script_timeout_ms, palette, cx),
                    palette,
                ),
                cx,
            ))
        })
}
