use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Enter as InputEnter, InputState};
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::RisukoCore;

use crate::shell::os_services;
use crate::ui::motion::{mo_enter, spinning_icon, EnterPreset};
use crate::ui::theme::RisukoPalette;
use crate::ui::{control_input, run_on_core, BoxUiAction};

pub struct LoginDialogView {
    core: Arc<RisukoCore>,
    email_input: Entity<InputState>,
    code_input: Entity<InputState>,
    otp_sent: bool,
    link_only: bool,
    busy: bool,
    github_waiting: bool,
    status_msg: Option<String>,
    on_close: BoxUiAction,
}

impl LoginDialogView {
    pub fn new(
        core: Arc<RisukoCore>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_close: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let t = core.i18n();
        let email_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(t.t("sync.login-email-placeholder")));
        let code_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t.t("sync.login-verify-code-placeholder"))
        });
        Self {
            core,
            email_input,
            code_input,
            otp_sent: false,
            link_only: false,
            busy: false,
            github_waiting: false,
            status_msg: None,
            on_close: Box::new(on_close),
        }
    }

    pub fn set_status(&mut self, msg: String, cx: &mut Context<Self>) {
        self.busy = false;
        self.github_waiting = false;
        self.status_msg = Some(msg);
        cx.notify();
    }

    fn send_otp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let email = self.email_input.read(cx).value().trim().to_string();
        if email.is_empty() {
            self.status_msg = Some(self.core.i18n().t("sync.login-invalid-email"));
            cx.notify();
            return;
        }
        self.busy = true;
        self.github_waiting = false;
        self.status_msg = None;
        cx.notify();
        let rx = run_on_core(
            &self.core,
            |core| async move { core.request_otp(&email).await },
        );
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                match res {
                    Ok(Ok(link_only)) => {
                        v.otp_sent = true;
                        v.link_only = link_only;
                        let key = if link_only {
                            "sync.login-link-only"
                        } else {
                            "sync.login-code-sent"
                        };
                        v.status_msg = Some(v.core.i18n().t(key));
                    }
                    Ok(Err(e)) => v.status_msg = Some(e),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn verify_otp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let email = self.email_input.read(cx).value().trim().to_string();
        let code = self.code_input.read(cx).value().trim().to_string();
        if email.is_empty() || code.is_empty() {
            self.status_msg = Some(self.core.i18n().t("sync.login-invalid-code"));
            cx.notify();
            return;
        }
        self.busy = true;
        cx.notify();
        let rx = run_on_core(&self.core, |core| async move {
            core.verify_otp(&email, &code).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update_in(cx, |v, window, cx| {
                v.busy = false;
                match res {
                    Ok(Ok(_)) => (v.on_close)(window, cx),
                    Ok(Err(e)) => {
                        v.status_msg = Some(e);
                        cx.notify();
                    }
                    Err(_) => {}
                }
            });
        })
        .detach();
    }
}

impl Render for LoginDialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let auth = self.core.auth_snapshot();

        v_flex()
            .w(px(400.))
            .rounded(px(8.))
            .bg(palette.bg)
            .border_1()
            .border_color(palette.border_strong)
            .shadow_xl()
            .overflow_hidden()
            .child(
                h_flex()
                    .px(px(20.))
                    .py(px(14.))
                    .border_b_1()
                    .border_color(palette.border)
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(14.5))
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child(t.t("sync.login-title")),
                    )
                    .child(
                        h_flex()
                            .id("login-close")
                            .w(px(26.))
                            .h(px(26.))
                            .rounded_full()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .text_color(palette.text_3)
                            .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                            .on_click(cx.listener(|this, _, window, cx| {
                                (this.on_close)(window, cx);
                            }))
                            .child(Icon::new(IconName::X).size(px(14.))),
                    ),
            )
            .child(
                v_flex()
                    .p(px(20.))
                    .gap(px(12.))
                    .when(auth.is_logged_in, |col| {
                        let label = auth
                            .user
                            .as_ref()
                            .and_then(|u| u.email.clone().or(u.github_username.clone()))
                            .unwrap_or_default();
                        col.child(
                            div()
                                .text_size(px(13.))
                                .text_color(palette.text_1)
                                .child(t.t_args("sync.login-logged-in-as", &[("email", &label)])),
                        )
                        .child(
                            h_flex()
                                .id("login-logout")
                                .h(px(32.))
                                .rounded(px(6.))
                                .bg(palette.danger)
                                .items_center()
                                .justify_center()
                                .gap(px(6.))
                                .when(self.busy, |el| el.opacity(0.65))
                                .when(!self.busy, |el| el.cursor_pointer())
                                .text_size(px(12.5))
                                .font_medium()
                                .text_color(gpui_kit::white())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if this.busy {
                                        return;
                                    }
                                    this.busy = true;
                                    cx.notify();
                                    let rx = run_on_core(&this.core, |core| async move {
                                        core.logout().await
                                    });
                                    cx.spawn_in(window, async move |this, cx| {
                                        let _ = rx.await;
                                        let _ = this.update_in(cx, |v, window, cx| {
                                            v.busy = false;
                                            (v.on_close)(window, cx);
                                        });
                                    })
                                    .detach();
                                }))
                                .when(self.busy, |el| {
                                    el.child(spinning_icon(
                                        IconName::RefreshCw,
                                        px(13.),
                                        gpui_kit::white(),
                                        "login-logout-spin",
                                        cx,
                                    ))
                                })
                                .child(t.t("sync.logout")),
                        )
                    })
                    .when(!auth.is_logged_in, |col| {
                        let step_body = if self.otp_sent {
                            v_flex()
                                .gap(px(10.))
                                .when(!self.link_only, |col| {
                                    col.child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(palette.text_2)
                                            .child(t.t("sync.login-verify-code")),
                                    )
                                    .child(
                                        div()
                                            .capture_action(cx.listener(
                                                |this, ev: &InputEnter, window, cx| {
                                                    if !ev.secondary && !ev.shift {
                                                        cx.stop_propagation();
                                                        this.verify_otp(window, cx);
                                                    }
                                                },
                                            ))
                                            .child(control_input(&self.code_input)),
                                    )
                                })
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(
                                            h_flex()
                                                .id("login-back")
                                                .h(px(32.))
                                                .px(px(12.))
                                                .rounded(px(6.))
                                                .border_1()
                                                .border_color(palette.border_strong)
                                                .items_center()
                                                .cursor_pointer()
                                                .hover(|s| s.bg(palette.surface_2))
                                                .text_size(px(12.5))
                                                .text_color(palette.text_1)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.otp_sent = false;
                                                    this.link_only = false;
                                                    this.status_msg = None;
                                                    cx.notify();
                                                }))
                                                .child(t.t("sync.login-back")),
                                        )
                                        .when(!self.link_only, |row| {
                                            row.child(
                                                h_flex()
                                                    .id("login-send-otp")
                                                    .flex_1()
                                                    .h(px(32.))
                                                    .rounded(px(6.))
                                                    .bg(palette.primary)
                                                    .items_center()
                                                    .justify_center()
                                                    .gap(px(6.))
                                                    .when(self.busy, |el| el.opacity(0.65))
                                                    .when(!self.busy, |el| {
                                                        el.cursor_pointer()
                                                            .hover(|s| s.bg(palette.primary_hover))
                                                    })
                                                    .text_size(px(12.5))
                                                    .font_medium()
                                                    .text_color(gpui_kit::white())
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.verify_otp(window, cx);
                                                    }))
                                                    .when(self.busy, |el| {
                                                        el.child(spinning_icon(
                                                            IconName::RefreshCw,
                                                            px(13.),
                                                            gpui_kit::white(),
                                                            "login-verify-spin",
                                                            cx,
                                                        ))
                                                    })
                                                    .child(t.t("sync.login-verify")),
                                            )
                                        }),
                                )
                        } else {
                            v_flex()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(palette.text_2)
                                        .child(t.t("sync.login-email")),
                                )
                                .child(
                                    div()
                                        .capture_action(cx.listener(
                                            |this, ev: &InputEnter, window, cx| {
                                                if !ev.secondary && !ev.shift {
                                                    cx.stop_propagation();
                                                    this.send_otp(window, cx);
                                                }
                                            },
                                        ))
                                        .child(control_input(&self.email_input)),
                                )
                                .child(
                                    h_flex()
                                        .id("login-send-otp")
                                        .h(px(32.))
                                        .rounded(px(6.))
                                        .bg(palette.primary)
                                        .items_center()
                                        .justify_center()
                                        .gap(px(6.))
                                        .when(self.busy, |el| el.opacity(0.65))
                                        .when(!self.busy, |el| {
                                            el.cursor_pointer()
                                                .hover(|s| s.bg(palette.primary_hover))
                                        })
                                        .text_size(px(12.5))
                                        .font_medium()
                                        .text_color(gpui_kit::white())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.send_otp(window, cx);
                                        }))
                                        .when(self.busy, |el| {
                                            el.child(spinning_icon(
                                                IconName::RefreshCw,
                                                px(13.),
                                                gpui_kit::white(),
                                                "login-otp-spin",
                                                cx,
                                            ))
                                        })
                                        .child(t.t("sync.login-send-code")),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(div().flex_1().h(px(1.)).bg(palette.border))
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_3)
                                                .child(t.t("sync.login-or")),
                                        )
                                        .child(div().flex_1().h(px(1.)).bg(palette.border)),
                                )
                                .child(
                                    h_flex()
                                        .id("login-github")
                                        .h(px(32.))
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(palette.border_strong)
                                        .bg(palette.bg)
                                        .hover(|s| s.bg(palette.surface_2))
                                        .items_center()
                                        .justify_center()
                                        .gap(px(6.))
                                        .cursor_pointer()
                                        .text_size(px(12.5))
                                        .font_medium()
                                        .text_color(palette.text_1)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.github_waiting = true;
                                            this.status_msg = None;
                                            let url = this.core.github_oauth_url();
                                            let _ = os_services::open_url(&url);
                                            cx.notify();
                                        }))
                                        .when(self.github_waiting, |el| {
                                            el.child(spinning_icon(
                                                IconName::RefreshCw,
                                                px(13.),
                                                palette.primary,
                                                "login-github-spin",
                                                cx,
                                            ))
                                        })
                                        .child(t.t("sync.login-github")),
                                )
                        };
                        col.child(mo_enter(
                            step_body,
                            SharedString::from(format!("login-step-{}", self.otp_sent)),
                            EnterPreset::TabEnter,
                            cx,
                        ))
                    })
                    .when_some(self.status_msg.clone(), |col, msg| {
                        col.child(mo_enter(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.primary)
                                .child(msg),
                            "login-status-msg",
                            EnterPreset::Fade,
                            cx,
                        ))
                    }),
            )
    }
}
