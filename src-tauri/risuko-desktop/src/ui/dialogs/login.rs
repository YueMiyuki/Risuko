use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Window,
};
use risuko_core::RisukoCore;

use crate::shell::os_services;
use crate::ui::theme::RisukoPalette;
use crate::ui::{run_on_core, BoxUiAction};

pub struct LoginDialogView {
    core: Arc<RisukoCore>,
    email_input: Entity<InputState>,
    code_input: Entity<InputState>,
    otp_sent: bool,
    busy: bool,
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
        let email_input = cx.new(|cx| InputState::new(window, cx).placeholder("you@example.com"));
        let code_input = cx.new(|cx| InputState::new(window, cx).placeholder("6-digit OTP code"));
        Self {
            core,
            email_input,
            code_input,
            otp_sent: false,
            busy: false,
            status_msg: None,
            on_close: Box::new(on_close),
        }
    }

    fn send_otp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let email = self.email_input.read(cx).value().trim().to_string();
        if email.is_empty() {
            return;
        }
        self.busy = true;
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
                    Ok(Ok(_)) => {
                        v.otp_sent = true;
                        v.status_msg = Some("Verification code sent to your email".to_string());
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
        let email = self.email_input.read(cx).value().trim().to_string();
        let code = self.code_input.read(cx).value().trim().to_string();
        if email.is_empty() || code.is_empty() {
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
        let auth = self.core.auth_snapshot();

        v_flex()
            .w(px(420.))
            .p_5()
            .gap_3()
            .rounded_xl()
            .bg(palette.bg)
            .border_1()
            .border_color(palette.border)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_base()
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child("Risuko Cloud Account"),
                    )
                    .child(
                        Button::new("login-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .on_click(cx.listener(|this, _, window, cx| {
                                (this.on_close)(window, cx);
                            })),
                    ),
            )
            .when(auth.is_logged_in, |col| {
                let label = auth
                    .user
                    .as_ref()
                    .and_then(|u| u.email.clone().or(u.github_username.clone()))
                    .unwrap_or_else(|| "Signed in".to_string());
                col.child(
                    v_flex()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .text_color(palette.text_1)
                                .child(format!("Signed in as {label}")),
                        )
                        .child(
                            Button::new("login-logout")
                                .danger()
                                .small()
                                .label("Sign Out")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let rx = run_on_core(&this.core, |core| async move {
                                        core.logout().await
                                    });
                                    cx.spawn_in(window, async move |this, cx| {
                                        let _ = rx.await;
                                        let _ = this.update_in(cx, |v, window, cx| {
                                            (v.on_close)(window, cx);
                                        });
                                    })
                                    .detach();
                                })),
                        ),
                )
            })
            .when(!auth.is_logged_in, |col| {
                col.child(
                    v_flex()
                        .gap_2p5()
                        .child(Input::new(&self.email_input))
                        .when(self.otp_sent, |c| c.child(Input::new(&self.code_input)))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("login-send-otp")
                                        .primary()
                                        .small()
                                        .loading(self.busy)
                                        .label(if self.otp_sent { "Verify Code" } else { "Send Email Code" })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            if this.otp_sent {
                                                this.verify_otp(window, cx);
                                            } else {
                                                this.send_otp(window, cx);
                                            }
                                        })),
                                )
                                .child(
                                    Button::new("login-github")
                                        .small()
                                        .label("Continue with GitHub")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let url = this.core.github_oauth_url();
                                            let _ = os_services::open_url(&url);
                                            this.status_msg = Some(
                                                "Complete sign-in in your browser; Risuko will receive the callback".to_string(),
                                            );
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
            .when_some(self.status_msg.clone(), |col, msg| {
                col.child(div().text_xs().text_color(palette.primary).child(msg))
            })
    }
}
