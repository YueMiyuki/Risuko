use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::TextareaState;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, AppContext as _, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::cookie_ops::{
    BrowserInfo, ImportedCookies, RetryWithCookiesPayload, APP_BOUND_COOKIES_ERROR,
};
use risuko_core::i18n::I18n;
use risuko_core::RisukoCore;
use serde_json::{Map, Value};

use crate::ui::motion::directional_icon;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{mono_font_family, sp, RisukoPalette};
use crate::ui::toast::{self, spawn_core, spawn_core_result};
use crate::ui::widgets::{pill_badge, BtnSize, ModalFrame, UiBtn};
use crate::ui::{control_textarea, BoxUiAction};

pub fn cookie_import_error_key(error: &str) -> &'static str {
    if error.contains(APP_BOUND_COOKIES_ERROR) {
        "task.task-cookie-app-bound"
    } else {
        "task.task-cookie-import-failed"
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CfBusy {
    Idle,
    LoadingBrowsers,
    Previewing,
    Retrying,
    CapturingUa,
}

pub struct CloudflareSpec {
    pub gid: String,
    pub host: String,
    pub url: String,
    pub task_name: String,
    pub retried: bool,
}

pub struct CloudflareDialogView {
    core: Arc<RisukoCore>,
    gid: String,
    host: String,
    url: String,
    task_name: String,
    retried: bool,
    browsers: Vec<BrowserInfo>,
    selected_browser: String,
    imported: Option<ImportedCookies>,
    ua_input: Entity<TextareaState>,
    skip_for_domain: bool,
    cookies_expanded: bool,
    busy: CfBusy,
    on_close: BoxUiAction,
}

impl CloudflareDialogView {
    pub fn new(
        core: Arc<RisukoCore>,
        spec: CloudflareSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_close: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let t = core.i18n();
        let saved_ua = Self::saved_user_agent(&core);
        let ua_ph = t.t("task.task-cloudflare-ua-placeholder");
        let ua_input = cx.new(|cx| {
            let mut s = TextareaState::new(window, cx).rows(2).placeholder(ua_ph);
            if !saved_ua.is_empty() {
                s.set_value(saved_ua, window, cx);
            }
            s
        });
        let mut view = Self {
            core,
            gid: spec.gid,
            host: spec.host,
            url: spec.url,
            task_name: spec.task_name,
            retried: spec.retried,
            browsers: Vec::new(),
            selected_browser: String::new(),
            imported: None,
            ua_input,
            skip_for_domain: false,
            cookies_expanded: false,
            busy: CfBusy::LoadingBrowsers,
            on_close: Box::new(on_close),
        };
        view.refresh_browsers(window, cx);
        view
    }

    pub fn gid(&self) -> &str {
        &self.gid
    }

    pub fn is_busy(&self) -> bool {
        matches!(self.busy, CfBusy::Previewing | CfBusy::Retrying)
    }

    fn saved_user_agent(core: &RisukoCore) -> String {
        core.get_config()
            .ok()
            .and_then(|v| {
                v.get("user-agent")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default()
    }

    fn refresh_browsers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        spawn_core(
            &self.core,
            |c| async move { c.list_browsers().await },
            window,
            cx,
            |v, res, _, cx| {
                if v.busy == CfBusy::LoadingBrowsers {
                    v.busy = CfBusy::Idle;
                }
                if let Ok(list) = res {
                    if v.selected_browser.is_empty() {
                        if let Some(first) = list.iter().find(|b| b.available) {
                            v.selected_browser = first.id.clone();
                        }
                    }
                    v.browsers = list;
                }
                cx.notify();
            },
        );
    }

    fn select_browser(&mut self, browser_id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_browser != browser_id {
            self.selected_browser = browser_id;
            self.imported = None;
            self.cookies_expanded = false;
            let saved = Self::saved_user_agent(&self.core);
            self.ua_input
                .update(cx, |s, cx| s.set_value(saved, window, cx));
            cx.notify();
        }
    }

    pub fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        if self.skip_for_domain && !self.host.is_empty() {
            self.core.skip_cloudflare_host(&self.host);
        }
        if !self.gid.is_empty() {
            self.core.clear_cloudflare_retried(&self.gid);
        }
        (self.on_close)(window, cx);
    }

    fn open_in_browser(&self, window: &mut Window, cx: &mut App) {
        if self.url.is_empty() {
            return;
        }
        toast::open_url(&self.url, &self.core.i18n(), window, cx);
    }

    fn capture_ua(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy == CfBusy::CapturingUa {
            return;
        }
        self.busy = CfBusy::CapturingUa;
        toast::info(
            self.core.i18n().t("task.task-cloudflare-ua-capturing-hint"),
            window,
            cx,
        );
        cx.notify();
        spawn_core_result(
            &self.core,
            |c| async move {
                let ua = c.capture_user_agent().await?;
                let saved = if !ua.trim().is_empty() {
                    let mut patch = Map::new();
                    patch.insert("user-agent".into(), Value::String(ua.clone()));
                    c.save_preference(Value::Object(patch), false).await.is_ok()
                } else {
                    false
                };
                Ok((ua, saved))
            },
            window,
            cx,
            |v, res, w, cx| {
                v.busy = CfBusy::Idle;
                let t = v.core.i18n();
                match res {
                    Ok((ua, saved)) if !ua.trim().is_empty() => {
                        v.ua_input
                            .update(cx, |s, cx| s.set_value(ua.clone(), w, cx));
                        let key = if saved {
                            "task.task-cloudflare-ua-captured-saved"
                        } else {
                            "task.task-cloudflare-ua-captured"
                        };
                        toast::success(format!("{}\n{ua}", t.t(key)), w, cx);
                    }
                    Ok(_) => toast::warning(t.t("task.task-cloudflare-ua-empty"), w, cx),
                    Err(e) => toast::error(
                        t.t_args("task.task-cloudflare-ua-failed", &[("error", &e)]),
                        w,
                        cx,
                    ),
                }
                cx.notify();
            },
        );
    }

    fn preview_cookies(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_browser.is_empty() || self.is_busy() {
            return;
        }
        let browser = self.selected_browser.clone();
        let target_url = if self.url.is_empty() {
            format!("https://{}", self.host)
        } else {
            self.url.clone()
        };
        self.busy = CfBusy::Previewing;
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move {
                c.import_browser_cookies(&browser, &target_url, false, None)
                    .await
            },
            window,
            cx,
            |v, res, w, cx| {
                v.busy = CfBusy::Idle;
                match res {
                    Ok(imp) => {
                        if v.ua_input.read(cx).value().trim().is_empty()
                            && !imp.user_agent.is_empty()
                        {
                            let ua = imp.user_agent.clone();
                            v.ua_input.update(cx, |s, cx| s.set_value(ua, w, cx));
                        }
                        v.imported = Some(imp);
                    }
                    Err(e) => {
                        let key = cookie_import_error_key(&e);
                        toast::error(v.core.i18n().t_args(key, &[("error", &e)]), w, cx);
                    }
                }
                cx.notify();
            },
        );
    }

    fn apply_and_retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.imported.is_none() || self.gid.is_empty() || self.is_busy() {
            return;
        }
        let ua = self.ua_input.read(cx).value().trim().to_string();
        if ua.is_empty() {
            toast::warning(
                self.core.i18n().t("task.task-cloudflare-ua-required"),
                window,
                cx,
            );
            return;
        }
        let browser = self.selected_browser.clone();
        let browser_name = self
            .browsers
            .iter()
            .find(|b| b.id == browser)
            .map(|b| b.name.clone())
            .unwrap_or_else(|| browser.clone());
        let target_url = if self.url.is_empty() {
            format!("https://{}", self.host)
        } else {
            self.url.clone()
        };
        let gid = self.gid.clone();
        self.busy = CfBusy::Retrying;
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move {
                let imp = c
                    .import_browser_cookies(&browser, &target_url, true, Some(ua.clone()))
                    .await?;
                let eff_ua = if imp.user_agent.trim().is_empty() {
                    ua
                } else {
                    imp.user_agent.clone()
                };
                c.retry_with_cookies(
                    &gid,
                    RetryWithCookiesPayload {
                        cookie: None,
                        user_agent: Some(eff_ua),
                    },
                )
                .await?;
                Ok(imp)
            },
            window,
            cx,
            move |v, res, w, cx| {
                v.busy = CfBusy::Idle;
                let t = v.core.i18n();
                match res {
                    Ok(imp) => {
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
                        (v.on_close)(w, cx);
                    }
                    Err(e) => {
                        let key = cookie_import_error_key(&e);
                        toast::error(t.t_args(key, &[("error", &e)]), w, cx);
                        cx.notify();
                    }
                }
            },
        );
    }

    fn render_browser_grid(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let mut grid = v_flex().gap(gap::BOUND);
        if self.busy == CfBusy::LoadingBrowsers && self.browsers.is_empty() {
            return grid.child(
                div()
                    .text_size(sp(11.))
                    .text_color(palette.text_3)
                    .child("…"),
            );
        }
        if self.browsers.is_empty() {
            return grid.child(
                div()
                    .text_size(sp(11.))
                    .text_color(palette.text_3)
                    .child(t.t("task.task-cookie-import-no-browsers")),
            );
        }
        let locked = self.is_busy();
        for pair in self.browsers.chunks(2) {
            let mut row = h_flex().flex_row_dir(cx).gap(gap::BOUND);
            for b in pair {
                let id = b.id.clone();
                let selected = self.selected_browser == b.id;
                let disabled = !b.available || locked;
                let suffix = if !b.available {
                    Some("n/a")
                } else if self.busy == CfBusy::Previewing && selected {
                    Some("...")
                } else {
                    None
                };
                row = row.child(
                    h_flex()
                        .id(SharedString::from(format!("cf-browser-{}", b.id)))
                        .flex_1()
                        .min_w_0()
                        .flex_row_dir(cx)
                        .items_center()
                        .justify_between()
                        .gap(gap::PEER)
                        .px(inset::CONTROL)
                        .py(inset::CONTROL)
                        .rounded(px(6.))
                        .border_1()
                        .border_color(if selected {
                            palette.primary
                        } else {
                            palette.border
                        })
                        .bg(if selected {
                            palette.primary_soft
                        } else {
                            palette.surface_1
                        })
                        .text_size(sp(11.))
                        .text_color(palette.text_1)
                        .when(disabled, |el| el.opacity(0.5))
                        .when(!disabled, |el| {
                            el.cursor_pointer()
                                .hover(|s| s.bg(palette.surface_2))
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.select_browser(id.clone(), w, cx);
                                }))
                        })
                        .child(div().flex_1().min_w_0().truncate().child(b.name.clone()))
                        .when_some(suffix, |el, s| {
                            el.child(div().text_size(sp(10.)).text_color(palette.text_3).child(s))
                        }),
                );
            }
            if pair.len() == 1 {
                row = row.child(div().flex_1());
            }
            grid = grid.child(row);
        }
        grid
    }

    fn render_cookie_drawer(
        &self,
        imp: &ImportedCookies,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        v_flex()
            .gap(gap::BOUND)
            .child(
                h_flex()
                    .id("cf-toggle-cookies")
                    .flex_row_dir(cx)
                    .items_center()
                    .gap(gap::BOUND)
                    .cursor_pointer()
                    .text_size(sp(10.5))
                    .text_color(palette.text_2)
                    .hover(|s| s.text_color(palette.text_1))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.cookies_expanded = !this.cookies_expanded;
                        cx.notify();
                    }))
                    .child(
                        Icon::new(if self.cookies_expanded {
                            IconName::ChevronDown
                        } else {
                            directional_icon(IconName::ChevronRight, t.is_rtl())
                        })
                        .size(px(12.)),
                    )
                    .child(t.t_args(
                        "task.task-cloudflare-show-cookies",
                        &[("count", &imp.cookies.len().to_string())],
                    )),
            )
            .when(self.cookies_expanded, |inner| {
                let mut list = v_flex()
                    .id("cf-cookie-table")
                    .max_h(px(140.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.bg)
                    .p(inset::CONTROL)
                    .gap(gap::BOUND);
                for c in &imp.cookies {
                    list = list.child(
                        div()
                            .text_size(sp(10.5))
                            .font_family(mono_font_family())
                            .text_color(palette.text_1)
                            .child(c.name.clone()),
                    );
                }
                inner.child(list.overflow_y_scrollbar())
            })
    }

    fn render_preview_card(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let title = match &self.imported {
            Some(imp) => t.t_args(
                "task.task-cloudflare-preview-title",
                &[("count", &imp.count.to_string())],
            ),
            None => t.t("task.task-cloudflare-preview"),
        };
        let badge = self.imported.as_ref().map(|imp| {
            if imp.has_cf_clearance {
                pill_badge("cf_clearance", palette.success, palette.success_soft)
            } else {
                pill_badge(
                    t.t("task.task-cloudflare-no-clearance-badge"),
                    palette.warning,
                    palette.warning_soft,
                )
            }
        });
        let capturing = self.busy == CfBusy::CapturingUa;

        v_flex()
            .gap(gap::PEER)
            .p(inset::WELL)
            .rounded(px(6.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.surface_1)
            .when(self.imported.is_none(), |el| el.opacity(0.7))
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .justify_between()
                    .gap(gap::PEER)
                    .child(
                        div()
                            .text_size(sp(11.5))
                            .font_medium()
                            .text_color(palette.text_1)
                            .child(title),
                    )
                    .when_some(badge, |row, b| row.child(b)),
            )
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
                                    .text_size(sp(10.5))
                                    .text_color(palette.text_3)
                                    .child(t.t("task.task-user-agent")),
                            )
                            .child(
                                UiBtn::new(
                                    "cf-detect-ua",
                                    t.t(if capturing {
                                        "task.task-cloudflare-ua-capturing"
                                    } else {
                                        "task.task-cloudflare-ua-detect"
                                    }),
                                )
                                .ghost()
                                .size(BtnSize::Xs)
                                .icon(IconName::WandSparkles)
                                .disabled(capturing)
                                .on_click(cx.listener(|this, _, w, cx| this.capture_ua(w, cx)))
                                .render(palette, cx),
                            ),
                    )
                    .child(
                        control_textarea(&self.ua_input, palette).font_family(mono_font_family()),
                    )
                    .child(
                        div()
                            .text_size(sp(10.5))
                            .text_color(palette.text_3)
                            .child(t.t("task.task-cloudflare-ua-hint")),
                    ),
            )
            .when_some(self.imported.as_ref(), |col, imp| {
                col.child(self.render_cookie_drawer(imp, t, palette, cx))
            })
    }

    fn render_footer(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let locked = self.is_busy();
        let has_imported = self.imported.is_some();
        h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(
                UiBtn::new("cf-dismiss", t.t("task.task-cloudflare-cancel"))
                    .ghost()
                    .disabled(locked)
                    .test_support()
                    .on_click(cx.listener(|this, _, w, cx| this.cancel(w, cx)))
                    .render(palette, cx),
            )
            .child(
                UiBtn::new("cf-open-browser", t.t("task.task-cloudflare-open-browser"))
                    .icon(IconName::ExternalLink)
                    .disabled(self.url.is_empty() || locked)
                    .test_support()
                    .on_click(cx.listener(|this, _, w, cx| this.open_in_browser(w, cx)))
                    .render(palette, cx),
            )
            .child(
                UiBtn::new(
                    "cf-retry",
                    t.t(if has_imported {
                        "task.task-cloudflare-retry"
                    } else {
                        "task.task-cloudflare-preview"
                    }),
                )
                .primary()
                .icon(if has_imported {
                    IconName::RefreshCw
                } else {
                    IconName::Eye
                })
                .loading(locked)
                .disabled(self.selected_browser.is_empty() || locked)
                .test_support()
                .on_click(cx.listener(move |this, _, w, cx| {
                    if has_imported {
                        this.apply_and_retry(w, cx);
                    } else {
                        this.preview_cookies(w, cx);
                    }
                }))
                .render(palette, cx),
            )
    }
}

impl Render for CloudflareDialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let max_body_h = window.viewport_size().height * 0.6;

        let body = v_flex()
            .id("cf-body-scroll")
            .max_h(max_body_h)
            .gap(gap::GROUP)
            .when(!self.task_name.is_empty(), |col| {
                col.child(
                    div()
                        .text_size(sp(12.))
                        .font_medium()
                        .text_color(palette.text_1)
                        .truncate()
                        .child(self.task_name.clone()),
                )
            })
            .child(
                div()
                    .text_size(sp(12.))
                    .text_color(if self.retried {
                        palette.warning
                    } else {
                        palette.text_2
                    })
                    .child(t.t(if self.retried {
                        "task.task-cloudflare-tls-fingerprint"
                    } else {
                        "task.task-cloudflare-explain"
                    })),
            )
            .when(!self.host.is_empty(), |col| {
                col.child(
                    h_flex()
                        .flex_row_dir(cx)
                        .gap(gap::BOUND)
                        .px(inset::WELL)
                        .py(inset::CONTROL)
                        .rounded(px(6.))
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.surface_1)
                        .text_size(sp(11.))
                        .child(
                            div()
                                .text_color(palette.text_3)
                                .child(format!("{}:", t.t("preferences.saved-cookies-host"))),
                        )
                        .child(
                            div()
                                .font_family(mono_font_family())
                                .text_color(palette.text_1)
                                .child(self.host.clone()),
                        ),
                )
            })
            .child(
                v_flex()
                    .gap(gap::BOUND)
                    .child(
                        div()
                            .text_size(sp(11.))
                            .text_color(palette.text_3)
                            .child(t.t("task.task-cloudflare-pick-browser")),
                    )
                    .child(self.render_browser_grid(&t, palette, cx)),
            )
            .child(self.render_preview_card(&t, palette, cx))
            .child(
                Checkbox::new("cf-skip-domain")
                    .checked(self.skip_for_domain)
                    .label(t.t("task.task-cloudflare-skip"))
                    .on_click(cx.listener(|this, v: &bool, _, cx| {
                        this.skip_for_domain = *v;
                        cx.notify();
                    })),
            );

        ModalFrame::new(
            "cloudflare-dialog",
            px(520.),
            t.t("task.task-cloudflare-title"),
            body.overflow_y_scrollbar(),
        )
        .icon_badge(IconName::ShieldAlert, palette.warning, palette.warning_soft)
        .footer(self.render_footer(&t, palette, cx))
        .test_support()
        .render(palette)
    }
}
