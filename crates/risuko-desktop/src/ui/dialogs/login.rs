use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Enter as InputEnter, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Window,
};
use risuko_core::RisukoCore;

use crate::ui::motion::{mo_enter, EnterPreset};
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
            InputState::new(window, cx).placeholder(t.t("sync.login-verify-code-placeholder"))
        });
        Self {
            core,
            email_input,
            code_input,
            step: LoginStep::Email {
                waiting_github: false,
            },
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
        if self.busy {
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
        if self.busy {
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
    fn render_step(
        &self,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        match self.step {
            LoginStep::Otp { link_only } => v_flex()
                .gap(px(10.))
                .when(!link_only, |col| {
                    col.child(
                        div()
                            .on_action(cx.listener(|this, _: &InputEnter, w, cx| {
                                this.verify_otp(w, cx);
                            }))
                            .child(control_input(&self.code_input)),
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
                .into_any_element(),
            LoginStep::Email { waiting_github } => {
                let has_github = !self.core.github_oauth_url().trim().is_empty();
                v_flex()
                    .gap(px(10.))
                    .child(field_box(
                        t.t("sync.login-email"),
                        div()
                            .on_action(cx.listener(|this, _: &InputEnter, w, cx| {
                                this.send_otp(w, cx);
                            }))
                            .child(control_input(&self.email_input)),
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
        }
    }
}

impl Render for LoginDialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            mo_enter(
                v_flex()
                    .gap(px(10.))
                    .child(self.render_step(&t, palette, cx))
                    .when_some(self.notice.clone(), |col, (is_err, msg)| {
                        col.child(status_banner(msg, is_err, palette))
                    }),
                SharedString::from(format!("login-step-{:?}", self.step)),
                EnterPreset::TabEnter,
                cx,
            )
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
