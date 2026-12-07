use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::animation::cubic_bezier;
use gpui_kit::base::motion::Transition;
use gpui_kit::component::input::{Enter as InputEnter, InputContentType, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, relative, App, AppContext as _, Context, Entity, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Window,
};
use risuko_core::RisukoCore;

use crate::ui::motion::swap_content;
use crate::ui::theme::RisukoPalette;
use crate::ui::toast::{self, spawn_core_result};
use crate::ui::widgets::{field_box, status_banner, ModalFrame, UiBtn};
use crate::ui::{control_input, BoxUiAction};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoginStep {
    Email { waiting_github: bool },
    Otp { link_only: bool },
}

pub struct LoginDialogView {
    core: Arc<RisukoCore>,
    email_input: Entity<InputState>,
    code_input: Entity<InputState>,
    step: LoginStep,
    focus_on_step: bool,
    busy: bool,
    notice: Option<(bool, String)>,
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
            InputState::new(window, cx)
                .placeholder(t.t("sync.login-verify-code-placeholder"))
                .validate(|value, _| value.trim().chars().count() <= 6)
        });
        if !core.auth_snapshot().is_logged_in {
            email_input.focus_handle(cx).focus(window, cx);
        }
        Self {
            core,
            email_input,
            code_input,
            step: LoginStep::Email {
                waiting_github: false,
            },
            focus_on_step: false,
            busy: false,
            notice: None,
            on_close: Box::new(on_close),
        }
    }

    pub fn set_status(&mut self, msg: String, cx: &mut Context<Self>) {
        self.busy = false;
        if let LoginStep::Email { waiting_github } = &mut self.step {
            *waiting_github = false;
        }
        self.notice = Some((true, msg));
        cx.notify();
    }

    fn send_otp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || matches!(self.step, LoginStep::Otp { .. }) {
            return;
        }
        let email = self.email_input.read(cx).value().trim().to_string();
        if email.is_empty() {
            let msg = self.core.i18n().t("sync.login-invalid-email");
            toast::warning(msg.clone(), window, cx);
            self.notice = Some((true, msg));
            cx.notify();
            return;
        }
        self.busy = true;
        self.step = LoginStep::Email {
            waiting_github: false,
        };
        self.notice = None;
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move { c.request_otp(&email).await },
            window,
            cx,
            |v, res, w, cx| {
                v.busy = false;
                match res {
                    Ok(link_only) => {
                        v.step = LoginStep::Otp { link_only };
                        v.focus_on_step = !link_only;
                        let msg = v.core.i18n().t(if link_only {
                            "sync.login-link-only"
                        } else {
                            "sync.login-code-sent"
                        });
                        toast::info(msg.clone(), w, cx);
                        v.notice = Some((false, msg));
                    }
                    Err(e) => {
                        toast::error(e.clone(), w, cx);
                        v.notice = Some((true, e));
                    }
                }
                cx.notify();
            },
        );
    }

    fn verify_otp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || !matches!(self.step, LoginStep::Otp { link_only: false }) {
            return;
        }
        let email = self.email_input.read(cx).value().trim().to_string();
        let code = self.code_input.read(cx).value().trim().to_string();
        if email.is_empty() || code.is_empty() {
            let msg = self.core.i18n().t("sync.login-invalid-code");
            toast::warning(msg.clone(), window, cx);
            self.notice = Some((true, msg));
            cx.notify();
            return;
        }
        self.busy = true;
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move { c.verify_otp(&email, &code).await },
            window,
            cx,
            |v, res, w, cx| {
                v.busy = false;
                match res {
                    Ok(_) => {
                        toast::success(v.core.i18n().t("sync.login-verify-success"), w, cx);
                        (v.on_close)(w, cx);
                    }
                    Err(e) => {
                        toast::error(e.clone(), w, cx);
                        v.notice = Some((true, e));
                        cx.notify();
                    }
                }
            },
        );
    }

    fn logout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        spawn_core_result(
            &self.core,
            |c| async move { c.logout().await },
            window,
            cx,
            |v, res, w, cx| {
                v.busy = false;
                match res {
                    Ok(()) => {
                        toast::info(v.core.i18n().t("sync.logout"), w, cx);
                        (v.on_close)(w, cx);
                    }
                    Err(e) => {
                        toast::error(e.clone(), w, cx);
                        v.notice = Some((true, e));
                        cx.notify();
                    }
                }
            },
        );
    }
    fn render_otp_step(
        &self,
        link_only: bool,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        v_flex()
            .gap(px(10.))
            .when(!link_only, |col| {
                col.child(
                    div()
                        .on_action(cx.listener(|this, ev: &InputEnter, w, cx| {
                            if !ev.secondary
                                && !ev.shift
                                && !this.code_input.read(cx).is_composing()
                            {
                                cx.stop_propagation();
                                this.verify_otp(w, cx);
                            }
                        }))
                        .child(
                            control_input(&self.code_input, palette)
                                .text_center()
                                .text_size(px(18.))
                                .content_type(InputContentType::OneTimeCode),
                        ),
                )
            })
            .child(
                h_flex()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        UiBtn::new("login-back", t.t("app.cancel"))
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.step = LoginStep::Email {
                                    waiting_github: false,
                                };
                                this.focus_on_step = true;
                                this.notice = None;
                                cx.notify();
                            }))
                            .render(palette, cx),
                    )
                    .when(!link_only, |row| {
                        row.child(
                            UiBtn::new("login-verify-otp", t.t("sync.login-verify"))
                                .primary()
                                .loading(self.busy)
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.verify_otp(w, cx);
                                }))
                                .render(palette, cx),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_email_step(
        &self,
        waiting_github: bool,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let has_github = !self.core.github_oauth_url().trim().is_empty();
        v_flex()
            .gap(px(10.))
            .child(field_box(
                t.t("sync.login-email"),
                div()
                    .on_action(cx.listener(|this, ev: &InputEnter, w, cx| {
                        if !ev.secondary && !ev.shift && !this.email_input.read(cx).is_composing() {
                            cx.stop_propagation();
                            this.send_otp(w, cx);
                        }
                    }))
                    .child(
                        control_input(&self.email_input, palette)
                            .content_type(InputContentType::EmailAddress),
                    ),
                palette,
            ))
            .child(
                UiBtn::new("login-send-otp", t.t("sync.login-send-code"))
                    .primary()
                    .loading(self.busy)
                    .on_click(cx.listener(|this, _, w, cx| this.send_otp(w, cx)))
                    .render(palette, cx),
            )
            .when(has_github, |col| {
                col.child(
                    h_flex()
                        .gap(px(8.))
                        .child(
                            div().flex_1().child(
                                UiBtn::new("login-github", t.t("sync.login-github"))
                                    .icon(if waiting_github {
                                        IconName::RefreshCw
                                    } else {
                                        IconName::ExternalLink
                                    })
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        let url = this.core.github_oauth_url();
                                        if toast::open_url(&url, &this.core.i18n(), w, cx) {
                                            this.step = LoginStep::Email {
                                                waiting_github: true,
                                            };
                                            this.notice = None;
                                            cx.notify();
                                        }
                                    }))
                                    .render(palette, cx),
                            ),
                        )
                        .when(waiting_github, |row| {
                            row.child(
                                UiBtn::new("login-github-cancel", t.t("app.cancel"))
                                    .ghost()
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.step = LoginStep::Email {
                                            waiting_github: false,
                                        };
                                        cx.notify();
                                    }))
                                    .render(palette, cx),
                            )
                        }),
                )
            })
            .into_any_element()
    }

    fn render_step(
        &self,
        step: LoginStep,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        match step {
            LoginStep::Otp { link_only } => self.render_otp_step(link_only, t, palette, cx),
            LoginStep::Email { waiting_github } => {
                self.render_email_step(waiting_github, t, palette, cx)
            }
        }
    }
}

impl Render for LoginDialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let auth = self.core.auth_snapshot();

        let body = if auth.is_logged_in {
            let user_label = auth
                .user
                .as_ref()
                .map(|u| {
                    u.email
                        .clone()
                        .or_else(|| u.github_username.clone())
                        .unwrap_or_else(|| u.id.clone())
                })
                .unwrap_or_default();
            v_flex()
                .gap(px(12.))
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(palette.text_1)
                        .child(user_label),
                )
                .child(
                    UiBtn::new("login-logout", t.t("sync.logout"))
                        .danger()
                        .loading(self.busy)
                        .on_click(cx.listener(|this, _, w, cx| this.logout(w, cx)))
                        .render(palette, cx),
                )
                .into_any_element()
        } else {
            let otp_sent = matches!(self.step, LoginStep::Otp { .. });
            let (code_step, opacity) = swap_content(
                "login-step",
                otp_sent,
                |_| {
                    Transition::new(Duration::from_millis(250))
                        .ease(cubic_bezier(0.25, 0.1, 0.25, 1.))
                },
                window,
                cx,
            );
            let entering = code_step == otp_sent;
            if entering && std::mem::take(&mut self.focus_on_step) {
                let input = if code_step {
                    &self.code_input
                } else {
                    &self.email_input
                };
                input.focus_handle(cx).focus(window, cx);
            }
            let shown_step = if code_step {
                match self.step {
                    LoginStep::Otp { link_only } => LoginStep::Otp { link_only },
                    LoginStep::Email { .. } => LoginStep::Otp { link_only: false },
                }
            } else {
                match self.step {
                    LoginStep::Email { waiting_github } => LoginStep::Email { waiting_github },
                    LoginStep::Otp { .. } => LoginStep::Email {
                        waiting_github: false,
                    },
                }
            };
            let direction = if code_step != t.is_rtl() { 1. } else { -1. };
            v_flex()
                .gap(px(10.))
                .child(
                    div()
                        .relative()
                        .min_h(px(180.))
                        .overflow_hidden()
                        .child(
                            div()
                                .relative()
                                .w_full()
                                .left(relative(direction * (1. - opacity)))
                                .opacity(opacity)
                                .child(self.render_step(shown_step, &t, palette, cx)),
                        )
                        .when(!entering, |el| {
                            el.child(div().absolute().inset_0().occlude())
                        }),
                )
                .when_some(self.notice.clone(), |col, (is_err, msg)| {
                    col.child(status_banner(msg, is_err, palette))
                })
                .into_any_element()
        };

        ModalFrame::new("login-dialog", px(400.), t.t("sync.login-title"), body)
            .closable(
                "login-close",
                cx.listener(|this, _, w, cx| {
                    if !this.busy {
                        (this.on_close)(w, cx);
                    }
                }),
            )
            .render(palette)
    }
}
