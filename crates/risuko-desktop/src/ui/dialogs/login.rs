use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::animation::cubic_bezier;
use gpui_kit::base::motion::Transition;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::{Enter as InputEnter, InputContentType, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, relative, App, AppContext as _, Context, Entity, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Window,
};
use risuko_core::cloud_auth::ServerAuthConfig;
use risuko_core::RisukoCore;

use crate::shell::os_services;
use crate::ui::motion::swap_content;
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::gap;
use crate::ui::theme::{sp, RisukoPalette};
use crate::ui::toast::{self, spawn_core_result};
use crate::ui::widgets::{field_box, status_banner, BtnSize, ModalFrame, UiBtn};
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
    last_otp_link_only: bool,
    focus_on_step: bool,
    busy: bool,
    error: Option<String>,
    server_config: Option<ServerAuthConfig>,
    on_close: BoxUiAction,
}

fn is_valid_email(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((local, domain)) = trimmed.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return false;
    }
    let Some((host, tld)) = domain.rsplit_once('.') else {
        return false;
    };
    !host.is_empty() && !tld.is_empty()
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
        let snap = core.auth_snapshot();
        if !snap.is_logged_in {
            email_input.focus_handle(cx).focus(window, cx);
        }
        let need_fetch = !snap.is_logged_in && snap.server_config.is_none();
        let this = Self {
            core,
            email_input,
            code_input,
            step: LoginStep::Email {
                waiting_github: false,
            },
            last_otp_link_only: false,
            focus_on_step: false,
            busy: false,
            error: None,
            server_config: snap.server_config,
            on_close: Box::new(on_close),
        };
        if need_fetch {
            spawn_core_result(
                &this.core,
                |c| async move { c.fetch_server_config().await },
                window,
                cx,
                |v, res, _, cx| {
                    if let Ok(cfg) = res {
                        v.server_config = Some(cfg);
                        cx.notify();
                    }
                },
            );
        }
        this
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    pub fn set_status(&mut self, msg: String, cx: &mut Context<Self>) {
        self.busy = false;
        if let LoginStep::Email { waiting_github } = &mut self.step {
            *waiting_github = false;
        }
        self.error = Some(msg);
        cx.notify();
    }

    fn email_enabled(&self) -> bool {
        self.server_config.as_ref().is_none_or(|cfg| cfg.email)
    }

    fn github_enabled(&self) -> bool {
        self.server_config
            .as_ref()
            .is_some_and(|cfg| cfg.github && cfg.login_handoff)
    }

    fn send_otp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || matches!(self.step, LoginStep::Otp { .. }) {
            return;
        }
        let email = self.email_input.read(cx).value().trim().to_string();
        if !is_valid_email(&email) {
            let msg = self.core.i18n().t("sync.login-invalid-email");
            toast::warning(msg.clone(), window, cx);
            self.error = Some(msg);
            cx.notify();
            return;
        }
        self.busy = true;
        self.step = LoginStep::Email {
            waiting_github: false,
        };
        self.error = None;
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
                        v.last_otp_link_only = link_only;
                        v.step = LoginStep::Otp { link_only };
                        v.focus_on_step = !link_only;
                        v.error = None;
                        let msg = v.core.i18n().t(if link_only {
                            "sync.login-link-only"
                        } else {
                            "sync.login-code-sent"
                        });
                        toast::info(msg, w, cx);
                    }
                    Err(e) => {
                        let msg = if e.trim().is_empty() {
                            v.core.i18n().t("sync.login-otp-fail")
                        } else {
                            e
                        };
                        toast::error(msg.clone(), w, cx);
                        v.error = Some(msg);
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
        if email.is_empty() || code.chars().count() != 6 {
            let msg = self.core.i18n().t("sync.login-invalid-code");
            toast::warning(msg.clone(), window, cx);
            self.error = Some(msg);
            cx.notify();
            return;
        }
        self.busy = true;
        self.error = None;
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
                        let msg = if e.trim().is_empty() {
                            v.core.i18n().t("sync.login-verify-fail")
                        } else {
                            e
                        };
                        toast::error(msg.clone(), w, cx);
                        v.error = Some(msg);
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
                        v.error = Some(e);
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
        let instruction = t.t(if link_only {
            "sync.login-link-only"
        } else {
            "sync.login-code-sent"
        });
        v_flex()
            .gap(gap::GROUP)
            .child(
                div()
                    .text_size(sp(13.))
                    .text_color(palette.text_2)
                    .child(paragraph(instruction)),
            )
            .when(!link_only, |col| {
                col.child(field_box(
                    t.t("sync.login-verify-code"),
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
                            control_input(&self.code_input, palette, cx)
                                .text_center()
                                .text_size(sp(18.))
                                .content_type(InputContentType::OneTimeCode),
                        ),
                    palette,
                ))
            })
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .justify_between()
                    .gap(gap::PEER)
                    .child(
                        UiBtn::new("login-back", t.t("sync.login-back"))
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.step = LoginStep::Email {
                                    waiting_github: false,
                                };
                                this.focus_on_step = true;
                                this.error = None;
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

    fn open_github_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.core.github_oauth_url();
        let failed = self.core.i18n().t("app.open-url-failed");
        self.step = LoginStep::Email {
            waiting_github: true,
        };
        self.error = None;
        cx.notify();
        let opened = cx
            .background_executor()
            .spawn(async move { os_services::open_url(&url) });
        cx.spawn_in(window, async move |this, cx| {
            if opened.await.is_ok() {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if matches!(this.step, LoginStep::Email { .. }) {
                    this.step = LoginStep::Email {
                        waiting_github: false,
                    };
                }
                toast::error(failed, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn render_email_step(
        &self,
        waiting_github: bool,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let email_enabled = self.email_enabled();
        let github_enabled = self.github_enabled();
        v_flex()
            .gap(gap::GROUP)
            .when(email_enabled, |col| {
                col.child(field_box(
                    t.t("sync.login-email"),
                    div()
                        .on_action(cx.listener(|this, ev: &InputEnter, w, cx| {
                            if !ev.secondary
                                && !ev.shift
                                && !this.email_input.read(cx).is_composing()
                            {
                                cx.stop_propagation();
                                this.send_otp(w, cx);
                            }
                        }))
                        .child(
                            control_input(&self.email_input, palette, cx)
                                .content_type(InputContentType::EmailAddress),
                        ),
                    palette,
                ))
                .child(
                    UiBtn::new("login-send-otp", t.t("sync.login-send-code"))
                        .primary()
                        .size(BtnSize::Md)
                        .loading(self.busy)
                        .on_click(cx.listener(|this, _, w, cx| this.send_otp(w, cx)))
                        .render(palette, cx),
                )
            })
            .when(email_enabled && github_enabled, |col| {
                col.child(
                    h_flex()
                        .items_center()
                        .gap(gap::PEER)
                        .my(gap::BOUND)
                        .child(div().flex_1().h(px(1.)).bg(palette.border))
                        .child(
                            div()
                                .text_size(sp(11.5))
                                .text_color(palette.text_3)
                                .child(t.t("sync.login-or")),
                        )
                        .child(div().flex_1().h(px(1.)).bg(palette.border)),
                )
            })
            .when(github_enabled, |col| {
                col.child(
                    h_flex()
                        .flex_row_dir(cx)
                        .gap(gap::PEER)
                        .child(
                            div().flex_1().child(
                                UiBtn::new("login-github", t.t("sync.login-github"))
                                    .size(BtnSize::Md)
                                    .icon(if waiting_github {
                                        IconName::LoaderCircle
                                    } else {
                                        IconName::Github
                                    })
                                    .loading(waiting_github)
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.open_github_login(w, cx);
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
            .when(!email_enabled && !github_enabled, |col| {
                col.child(
                    div()
                        .text_size(sp(13.))
                        .text_color(palette.text_3)
                        .child(paragraph(t.t("sync.login-no-methods"))),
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
        if self.server_config.is_none() && auth.server_config.is_some() {
            self.server_config = auth.server_config.clone();
        }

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
                .gap(gap::GROUP)
                .child(
                    div()
                        .text_size(sp(13.))
                        .text_color(palette.text_1)
                        .child(format!("{} {user_label}", t.t("sync.login-logged-in-as"))),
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
                    LoginStep::Email { .. } => LoginStep::Otp {
                        link_only: self.last_otp_link_only,
                    },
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
                .gap(gap::GROUP)
                .child(
                    div()
                        .relative()
                        .min_h(px(195.))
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
                .when_some(self.error.clone(), |col, msg| {
                    col.child(status_banner(msg, true, palette))
                })
                .into_any_element()
        };

        ModalFrame::new("login-dialog", px(400.), t.t("sync.login-title"), body)
            .closable(
                "login-close",
                t.t("window.close"),
                cx.listener(|this, _, w, cx| {
                    if !this.busy {
                        (this.on_close)(w, cx);
                    }
                }),
            )
            .render(palette, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::is_valid_email;

    #[test]
    fn validates_email_addresses_matching_pre_gpui_regex() {
        assert!(is_valid_email("user@example.com"));
        assert!(is_valid_email("a.b+c@sub.domain.org"));
        assert!(!is_valid_email(""));
        assert!(!is_valid_email("not-an-email"));
        assert!(!is_valid_email("a@b"));
        assert!(!is_valid_email("a@b."));
        assert!(!is_valid_email("a b@example.com"));
        assert!(!is_valid_email("a@@example.com"));
    }
}
