use risuko_core::slsk_ops::PasswordStore;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::InputContentType;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, ClipboardItem, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::preferences::{random_port_in_range, random_secret_token, UA_PRESETS};
use risuko_core::utils::format::{build_rpc_url, format_local_datetime_with_secs};
use risuko_core::utils::saved_login::saved_logins;
use serde_json::json;

use crate::shell::{protocol_handlers, ShellBus, ShellCommand};
use crate::ui::motion::rtl_icon;
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{mono_font_family, sp, RisukoPalette};
use crate::ui::toast::{self, spawn_core_result};
use crate::ui::widgets::{narrow_control, pill_badge, BtnSize, IconBtn, UiBtn};
use crate::ui::{control_input, control_select, control_textarea, prompt_directory};

use super::helpers::{
    cfg_u64, checkbox_row, field_column, fields_row, pending_checkbox_row, pref_banner,
    section_card, SectionHeaderSpec,
};
use super::state::{set_input_value, set_textarea_value, PrefModal};
use super::{PreferencesView, SlskPasswordState};

impl PreferencesView {
    pub(super) fn render_adv_ed2k(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let body = v_flex()
            .w_full()
            .gap(gap::GROUP)
            .child(field_column(
                t.t("preferences.ed2k-server"),
                Some(t.t("preferences.ed2k-server-tips")),
                control_textarea(&self.adv_inputs.ed2k_server, palette).into_any_element(),
                palette,
            ))
            .child(checkbox_row(
                "sw-ed2k-kad",
                t.t("preferences.ed2k-enable-kad"),
                Some(t.t("preferences.ed2k-enable-kad-tips")),
                self.draft.flag("ed2k-enable-kad"),
                palette,
                cx,
                cx.listener(|v, val: &bool, _, cx| {
                    v.draft.set_flag("ed2k-enable-kad", *val);
                    cx.notify();
                }),
            ))
            .child(field_column(
                t.t("preferences.ed2k-kad-port"),
                Some(t.t("preferences.ed2k-kad-port-tips")),
                narrow_control(
                    px(160.),
                    control_input(&self.adv_inputs.ed2k_kad_port, palette, cx),
                    cx,
                ),
                palette,
            ))
            .child(self.draft_checkbox_row(
                "cb-ed2k-upload",
                "ed2k-enable-upload",
                t.t("preferences.ed2k-enable-upload"),
                Some(t.t("preferences.ed2k-enable-upload-tips")),
                palette,
                cx,
            ));

        section_card(
            SectionHeaderSpec {
                icon: IconName::Server,
                title: t.t("preferences.ed2k-server"),
                subtitle: None,
                highlighted: self.highlight_starts_with("preferences.ed2k-")
                    && !self.is_highlighted("preferences.ed2k-port"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    pub(super) fn render_adv_soulseek(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let body = v_flex()
            .w_full()
            .gap(gap::GROUP)
            .child(self.draft_checkbox_row(
                "cb-slsk-enable",
                "slsk-enable",
                t.t("preferences.slsk-enable"),
                Some(t.t("preferences.slsk-enable-tips")),
                palette,
                cx,
            ))
            .child(self.render_slsk_account_fields(t, palette, cx))
            .child(self.render_slsk_download_fields(t, palette, cx))
            .child(self.render_slsk_share_fields(t, palette, cx));

        section_card(
            SectionHeaderSpec {
                icon: IconName::Server,
                title: t.t("preferences.slsk"),
                subtitle: None,
                highlighted: self.highlight_starts_with("preferences.slsk"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_slsk_account_fields(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let busy = self.slsk_password_state == SlskPasswordState::Busy;
        let save_btn = UiBtn::new("slsk-password-save", t.t("preferences.slsk-password-save"))
            .size(BtnSize::Sm)
            .loading(busy)
            .disabled(busy)
            .on_click(cx.listener(|v, _, w, cx| v.save_slsk_password(w, cx)))
            .render(palette, cx);
        let forget_btn = UiBtn::new(
            "slsk-password-forget",
            t.t("preferences.slsk-password-forget"),
        )
        .size(BtnSize::Sm)
        .disabled(busy)
        .on_click(cx.listener(|v, _, w, cx| v.forget_slsk_password(w, cx)))
        .render(palette, cx);
        let badge = match self.slsk_password_state {
            SlskPasswordState::Saved => Some(pill_badge(
                t.t("preferences.slsk-password-status-saved"),
                palette.success,
                palette.success.opacity(0.14),
            )),
            SlskPasswordState::Unset => Some(pill_badge(
                t.t("preferences.slsk-password-status-unset"),
                palette.text_3,
                palette.surface_2,
            )),
            SlskPasswordState::Unknown | SlskPasswordState::Busy => None,
        };
        v_flex()
            .w_full()
            .gap(gap::GROUP)
            .child(
                fields_row(cx)
                    .child(field_column(
                        t.t("preferences.slsk-username"),
                        None,
                        control_input(&self.adv_inputs.slsk_username, palette, cx)
                            .into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        t.t("preferences.slsk-password"),
                        Some(t.t("preferences.slsk-password-tips")),
                        control_input(&self.adv_inputs.slsk_password, palette, cx)
                            .mask_toggle()
                            .into_any_element(),
                        palette,
                    )),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .flex_wrap()
                    .gap(gap::PEER)
                    .child(save_btn)
                    .child(forget_btn)
                    .children(badge),
            )
            .child(field_column(
                t.t("preferences.slsk-server"),
                Some(t.t("preferences.slsk-server-tips")),
                control_input(&self.adv_inputs.slsk_server, palette, cx).into_any_element(),
                palette,
            ))
            .child(field_column(
                t.t("preferences.slsk-listen-port"),
                Some(t.t("preferences.slsk-listen-port-tips")),
                narrow_control(
                    px(160.),
                    control_input(&self.adv_inputs.slsk_port, palette, cx),
                    cx,
                ),
                palette,
            ))
    }

    fn render_slsk_share_fields(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        v_flex()
            .w_full()
            .gap(gap::GROUP)
            .child(self.draft_checkbox_row(
                "cb-slsk-share",
                "slsk-share-enable",
                t.t("preferences.slsk-share-enable"),
                Some(t.t("preferences.slsk-share-enable-tips")),
                palette,
                cx,
            ))
            .child(field_column(
                t.t("preferences.slsk-share-dirs"),
                Some(t.t("preferences.slsk-share-dirs-tips")),
                control_textarea(&self.adv_inputs.slsk_share_dirs, palette).into_any_element(),
                palette,
            ))
            .child(
                fields_row(cx)
                    .child(field_column(
                        t.t("preferences.slsk-upload-slots"),
                        Some(t.t("preferences.slsk-upload-slots-tips")),
                        control_input(&self.adv_inputs.slsk_slots, palette, cx).into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        t.t("preferences.slsk-max-queued-per-user"),
                        Some(t.t("preferences.slsk-max-queued-per-user-tips")),
                        control_input(&self.adv_inputs.slsk_queue, palette, cx).into_any_element(),
                        palette,
                    )),
            )
    }

    fn render_slsk_download_fields(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        v_flex()
            .w_full()
            .gap(gap::GROUP)
            .child(field_column(
                t.t("preferences.slsk-download-dir"),
                Some(t.t("preferences.slsk-download-dir-tips")),
                h_flex()
                    .flex_row_dir(cx)
                    .w_full()
                    .gap(gap::PEER)
                    .child(div().flex_1().min_w_0().child(control_input(
                        &self.adv_inputs.slsk_dir,
                        palette,
                        cx,
                    )))
                    .child(
                        UiBtn::new(
                            "slsk-dir-browse",
                            t.t("preferences.slsk-download-dir-browse"),
                        )
                        .size(BtnSize::Sm)
                        .on_click(cx.listener(|v, _, w, cx| v.pick_slsk_dir(w, cx)))
                        .render(palette, cx),
                    )
                    .into_any_element(),
                palette,
            ))
            .child(self.draft_checkbox_row(
                "cb-slsk-parent-folder",
                "slsk-file-in-parent-folder",
                t.t("preferences.slsk-file-in-parent-folder"),
                Some(t.t("preferences.slsk-file-in-parent-folder-tips")),
                palette,
                cx,
            ))
    }

    pub(super) fn refresh_slsk_password_state(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.slsk_password_state == SlskPasswordState::Busy {
            return;
        }
        spawn_core_result(
            &self.core,
            |c| async move { Ok::<bool, String>(c.slsk_has_password_async().await) },
            window,
            cx,
            |v, res, _, cx| {
                if v.slsk_password_state == SlskPasswordState::Busy {
                    return;
                }
                if let Ok(saved) = res {
                    v.slsk_password_state = if saved {
                        SlskPasswordState::Saved
                    } else {
                        SlskPasswordState::Unset
                    };
                    cx.notify();
                }
            },
        );
    }

    fn pick_slsk_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = prompt_directory(cx);
        cx.spawn_in(window, async move |this, cx| {
            let picked = match rx.await {
                Ok(Ok(picked)) => Ok(picked.and_then(|paths| paths.into_iter().next())),
                Ok(Err(error)) => Err(error.to_string()),
                Err(error) => Err(error.to_string()),
            };
            let _ = this.update_in(cx, |v, w, cx| match picked {
                Ok(Some(path)) => {
                    set_input_value(&v.adv_inputs.slsk_dir, &path.to_string_lossy(), w, cx);
                    toast::info(v.core.i18n().t("preferences.slsk-dir-picked"), w, cx);
                }
                Ok(None) => {}
                Err(error) => toast::error(error, w, cx),
            });
        })
        .detach();
    }

    // Anything typed while the keychain was busy is kept
    pub(super) fn clear_slsk_password_if(
        &mut self,
        was: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.adv_inputs.slsk_password.read(cx).value() == was {
            set_input_value(&self.adv_inputs.slsk_password, "", window, cx);
        }
    }

    fn save_slsk_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.slsk_password_state == SlskPasswordState::Busy {
            return;
        }
        let password = self.adv_inputs.slsk_password.read(cx).value().to_string();
        if password.is_empty() {
            toast::warning(
                self.core.i18n().t("preferences.slsk-password-empty"),
                window,
                cx,
            );
            return;
        }
        let prev = self.slsk_password_state;
        self.slsk_password_state = SlskPasswordState::Busy;
        cx.notify();
        let typed = password.clone();
        spawn_core_result(
            &self.core,
            move |c| async move { c.slsk_save_password(&password).await },
            window,
            cx,
            move |v, res, w, cx| {
                match res {
                    Ok(store) => {
                        v.slsk_password_state = SlskPasswordState::Saved;
                        v.clear_slsk_password_if(&typed, w, cx);
                        match store {
                            PasswordStore::Keychain => toast::success(
                                v.core.i18n().t("preferences.slsk-password-saved"),
                                w,
                                cx,
                            ),
                            PasswordStore::File => toast::warning(
                                v.core.i18n().t("preferences.slsk-password-saved-file"),
                                w,
                                cx,
                            ),
                        }
                    }
                    Err(e) => {
                        v.slsk_password_state = prev;
                        toast::error(e, w, cx);
                    }
                }
                cx.notify();
            },
        );
    }

    fn forget_slsk_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.slsk_password_state == SlskPasswordState::Busy {
            return;
        }
        let prev = self.slsk_password_state;
        self.slsk_password_state = SlskPasswordState::Busy;
        cx.notify();
        let typed = self.adv_inputs.slsk_password.read(cx).value().to_string();
        spawn_core_result(
            &self.core,
            move |c| async move { c.slsk_forget_password().await },
            window,
            cx,
            move |v, res, w, cx| {
                match res {
                    Ok(()) => {
                        v.slsk_password_state = SlskPasswordState::Unset;
                        v.clear_slsk_password_if(&typed, w, cx);
                        toast::success(
                            v.core.i18n().t("preferences.slsk-password-forgotten"),
                            w,
                            cx,
                        );
                    }
                    Err(e) => {
                        v.slsk_password_state = prev;
                        toast::error(e, w, cx);
                    }
                }
                cx.notify();
            },
        );
    }

    pub(super) fn render_adv_ftp_sftp(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let body = v_flex()
            .w_full()
            .gap(gap::GROUP)
            .child(
                fields_row(cx)
                    .child(field_column(
                        t.t("preferences.ftp-username"),
                        None,
                        control_input(&self.adv_inputs.ftp_user, palette, cx).into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        t.t("preferences.ftp-password"),
                        None,
                        control_input(&self.adv_inputs.ftp_passwd, palette, cx)
                            .content_type(InputContentType::Password)
                            .mask_toggle()
                            .into_any_element(),
                        palette,
                    )),
            )
            .child(
                fields_row(cx)
                    .child(field_column(
                        t.t("preferences.sftp-private-key"),
                        None,
                        control_input(&self.adv_inputs.sftp_private_key, palette, cx)
                            .into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        t.t("preferences.sftp-key-passphrase"),
                        None,
                        control_input(&self.adv_inputs.sftp_passphrase, palette, cx)
                            .content_type(InputContentType::Password)
                            .mask_toggle()
                            .into_any_element(),
                        palette,
                    )),
            );
        section_card(
            SectionHeaderSpec {
                icon: IconName::FileKey,
                title: t.t("preferences.ftp-sftp-settings"),
                subtitle: Some(t.t("preferences.ftp-sftp-settings-tips")),
                highlighted: self.is_highlighted("preferences.ftp-sftp-settings"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    pub(super) fn render_adv_saved_credentials(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let vault_on = self.core.vault.enabled_if_ready().unwrap_or(false);
        let vault_row = h_flex()
            .flex_row_dir(cx)
            .w_full()
            .items_center()
            .gap(gap::PEER)
            .px(inset::WELL)
            .py(inset::CONTROL)
            .rounded(px(6.))
            .bg(if vault_on {
                palette.success_soft
            } else {
                palette.surface_2
            })
            .border_1()
            .border_color(if vault_on {
                palette.success.opacity(0.35)
            } else {
                palette.border
            })
            .child(
                Icon::new(if vault_on {
                    IconName::ShieldCheck
                } else {
                    IconName::ShieldOff
                })
                .size(px(15.))
                .text_color(if vault_on {
                    palette.success
                } else {
                    palette.text_3
                }),
            )
            .child(
                div()
                    .text_size(sp(12.))
                    .text_color(palette.text_1)
                    .child(t.t(if vault_on {
                        "preferences.vault-enabled"
                    } else {
                        "preferences.vault-disabled"
                    })),
            );

        let logins = saved_logins(&self.sinks);
        let mut body = v_flex().w_full().gap(gap::PEER).child(vault_row);
        if logins.is_empty() {
            body = body.child(
                div()
                    .text_size(sp(12.))
                    .text_color(palette.text_3)
                    .child(t.t("preferences.saved-logins-empty")),
            );
        } else {
            for login in logins {
                body = body.child(
                    h_flex()
                        .flex_row_dir(cx)
                        .w_full()
                        .items_center()
                        .gap(gap::PEER)
                        .px(inset::WELL)
                        .py(inset::CONTROL)
                        .rounded(px(6.))
                        .bg(palette.surface_1)
                        .border_1()
                        .border_color(palette.border)
                        .child(
                            div()
                                .text_size(sp(12.5))
                                .font_medium()
                                .text_color(palette.text_1)
                                .child(login.label),
                        )
                        .child(pill_badge(
                            login.protocol.to_ascii_uppercase(),
                            palette.text_2,
                            palette.surface_2,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(mono_font_family())
                                .text_size(sp(11.5))
                                .text_color(palette.text_3)
                                .child(login.account),
                        ),
                );
            }
        }
        section_card(
            SectionHeaderSpec {
                icon: IconName::KeyRound,
                title: t.t("preferences.saved-credentials"),
                subtitle: Some(t.t("preferences.saved-logins-description")),
                highlighted: self.is_highlighted("preferences.saved-credentials"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    pub(super) fn render_adv_auto_update(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let last_ts = cfg_u64(&self.config, "last-check-update-time", 0);
        let desc = if last_ts > 0 {
            format!(
                "{}: {}",
                t.t("preferences.last-check-update-time"),
                format_local_datetime_with_secs(last_ts)
            )
        } else {
            t.t("preferences.last-check-update-time")
        };
        let check_btn = UiBtn::new("adv-check-updates", t.t("app.check-updates-now"))
            .size(BtnSize::Sm)
            .on_click(cx.listener(|_, _, _, cx| {
                cx.global::<ShellBus>().send(ShellCommand::CheckForUpdates);
            }))
            .render(palette, cx);
        let body = v_flex()
            .w_full()
            .gap(gap::PEER)
            .child(self.draft_checkbox_row(
                "cb-auto-check-update",
                "auto-check-update",
                t.t("preferences.auto-check-update"),
                Some(desc),
                palette,
                cx,
            ))
            .child(h_flex().flex_row_dir(cx).child(check_btn));
        section_card(
            SectionHeaderSpec {
                icon: IconName::Download,
                title: t.t("preferences.auto-update"),
                subtitle: None,
                highlighted: self.is_highlighted("preferences.auto-update")
                    || self.is_highlighted("preferences.auto-check-update"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    pub(super) fn render_adv_m3u8(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        section_card(
            SectionHeaderSpec {
                icon: IconName::FileText,
                title: t.t("preferences.m3u8-output-format"),
                subtitle: None,
                highlighted: self.is_highlighted("preferences.m3u8-output-format"),
                action: None,
            },
            field_column(
                t.t("preferences.m3u8-output-format-label"),
                None,
                narrow_control(px(200.), control_select(&self.adv_selects.m3u8_format), cx),
                palette,
            ),
            palette,
            cx,
        )
    }

    pub(super) fn render_adv_media(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        section_card(
            SectionHeaderSpec {
                icon: IconName::Video,
                title: t.t("preferences.media-settings"),
                subtitle: Some(t.t("preferences.media-settings-tips")),
                highlighted: self.is_highlighted("preferences.media-settings")
                    || self.is_highlighted("preferences.media-format"),
                action: None,
            },
            field_column(
                t.t("preferences.media-format"),
                Some(t.t("preferences.media-format-tips")),
                control_input(&self.adv_inputs.media_format, palette, cx).into_any_element(),
                palette,
            ),
            palette,
            cx,
        )
    }

    pub(super) fn render_adv_rpc(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let exposed = !matches!(
            self.draft.rpc_host.as_str(),
            "127.0.0.1" | "localhost" | "::1" | ""
        );
        let body = v_flex()
            .w_full()
            .gap(gap::GROUP)
            .child(field_column(
                t.t("preferences.rpc-host"),
                None,
                narrow_control(px(280.), control_select(&self.adv_selects.rpc_host), cx),
                palette,
            ))
            .when(exposed, |el| {
                el.child(pref_banner(
                    IconName::TriangleAlert,
                    t.t("preferences.rpc-host-exposed-tips"),
                    palette.warning,
                    palette.warning_soft,
                    cx,
                ))
            })
            .child(self.render_adv_rpc_port_and_secret(t, palette, cx))
            .child(self.render_adv_rpc_actions(t, palette, cx))
            .child(self.draft_checkbox_row(
                "cb-rpc-allow-origin-all",
                "rpc-allow-origin-all",
                t.t("preferences.rpc-allow-origin-all"),
                Some(t.t("preferences.rpc-allow-origin-all-tips")),
                palette,
                cx,
            ))
            .child(self.draft_checkbox_row(
                "cb-rpc-any-dir",
                "rpc-allow-any-dir",
                t.t("preferences.rpc-allow-any-dir"),
                Some(t.t("preferences.rpc-allow-any-dir-tips")),
                palette,
                cx,
            ));

        section_card(
            SectionHeaderSpec {
                icon: IconName::Cable,
                title: t.t("preferences.rpc"),
                subtitle: None,
                highlighted: self.highlight_starts_with("preferences.rpc"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_adv_rpc_port_and_secret(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let port_row = h_flex()
            .flex_row_dir(cx)
            .w_full()
            .items_center()
            .gap(gap::PEER)
            .child(control_input(&self.adv_inputs.rpc_port, palette, cx).flex_1())
            .child(
                IconBtn::new("roll-rpc-port", IconName::Dices)
                    .input_addon()
                    .tooltip(t.t("preferences.randomize-port"))
                    .on_click(cx.listener(|v, _, w, cx| {
                        let p = random_port_in_range(16800, 20000);
                        set_input_value(&v.adv_inputs.rpc_port, &p.to_string(), w, cx);
                    }))
                    .render(palette),
            );
        let secret_row = h_flex()
            .flex_row_dir(cx)
            .w_full()
            .items_center()
            .gap(gap::PEER)
            .child(
                control_input(&self.adv_inputs.rpc_secret, palette, cx)
                    .content_type(InputContentType::Password)
                    .mask_toggle()
                    .flex_1(),
            )
            .child(
                IconBtn::new("roll-rpc-secret", IconName::Dices)
                    .input_addon()
                    .tooltip(t.t("preferences.generate-rpc-secret"))
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.roll_secret(&v.adv_inputs.rpc_secret.clone(), false, w, cx);
                    }))
                    .render(palette),
            );
        fields_row(cx)
            .child(field_column(
                t.t("preferences.rpc-listen-port"),
                None,
                port_row.into_any_element(),
                palette,
            ))
            .child(field_column(
                t.t("preferences.rpc-secret"),
                None,
                secret_row.into_any_element(),
                palette,
            ))
    }

    fn render_adv_rpc_actions(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        h_flex()
            .flex_row_dir(cx)
            .items_center()
            .gap(gap::GROUP)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .id("rpc-docs-link")
                    .gap(gap::BOUND)
                    .items_center()
                    .cursor_pointer()
                    .text_size(sp(11.5))
                    .text_color(palette.primary)
                    .on_click(cx.listener(|v, _, w, cx| {
                        toast::open_url(
                            "https://risuko.app/docs/architecture/rpc",
                            &v.core.i18n(),
                            w,
                            cx,
                        );
                    }))
                    .child(t.t("preferences.rpc-secret-tips"))
                    .child(rtl_icon(IconName::ExternalLink, t.is_rtl()).size(px(12.))),
            )
            .child(
                UiBtn::new("copy-rpc-url", t.t("preferences.copy-rpc-url"))
                    .icon(IconName::Copy)
                    .size(BtnSize::Sm)
                    .test_support()
                    .on_click(cx.listener(|v, _, w, cx| {
                        let port = v
                            .adv_inputs
                            .rpc_port
                            .read(cx)
                            .value()
                            .trim()
                            .parse::<u16>()
                            .unwrap_or(16800);
                        let secret = v.adv_inputs.rpc_secret.read(cx).value().to_string();
                        let url = build_rpc_url("127.0.0.1", port, &secret);
                        v.core.mark_clipboard_self_write(url.clone());
                        cx.write_to_clipboard(ClipboardItem::new_string(url));
                        toast::success(v.core.i18n().t("share.copied"), w, cx);
                    }))
                    .render(palette, cx),
            )
    }

    pub(super) fn render_adv_pbh(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let enabled = self.draft.flag("pbh-enable");
        let port_val = {
            let s = self.adv_inputs.pbh_port.read(cx).value().trim().to_string();
            if s.is_empty() {
                "16801".to_string()
            } else {
                s
            }
        };
        let mut body = v_flex()
            .w_full()
            .gap(gap::GROUP)
            .child(self.draft_checkbox_row(
                "cb-pbh-enable",
                "pbh-enable",
                t.t("preferences.pbh-enable"),
                Some(t.t("preferences.pbh-enable-tips")),
                palette,
                cx,
            ));
        if enabled {
            let port_row = h_flex()
                .flex_row_dir(cx)
                .w_full()
                .items_center()
                .gap(gap::PEER)
                .child(control_input(&self.adv_inputs.pbh_port, palette, cx).flex_1())
                .child(
                    IconBtn::new("roll-pbh-port", IconName::Dices)
                        .input_addon()
                        .tooltip(t.t("preferences.randomize-port"))
                        .on_click(cx.listener(|v, _, w, cx| {
                            let p = random_port_in_range(16801, 20000);
                            set_input_value(&v.adv_inputs.pbh_port, &p.to_string(), w, cx);
                        }))
                        .render(palette),
                );
            let sec_row = h_flex()
                .flex_row_dir(cx)
                .w_full()
                .items_center()
                .gap(gap::PEER)
                .child(
                    control_input(&self.adv_inputs.pbh_secret, palette, cx)
                        .content_type(InputContentType::Password)
                        .mask_toggle()
                        .flex_1(),
                )
                .child(
                    IconBtn::new("roll-pbh-secret", IconName::Dices)
                        .input_addon()
                        .tooltip(t.t("preferences.generate-pbh-rpc-secret"))
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.roll_secret(&v.adv_inputs.pbh_secret.clone(), true, w, cx);
                        }))
                        .render(palette),
                );
            body = body.child(
                fields_row(cx)
                    .child(field_column(
                        t.t("preferences.pbh-listen-port"),
                        None,
                        port_row.into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        t.t("preferences.pbh-rpc-secret"),
                        None,
                        sec_row.into_any_element(),
                        palette,
                    )),
            );
        }
        body = body.child(
            div()
                .text_size(sp(11.))
                .text_color(palette.text_3)
                .child(paragraph(t.t_args(
                    "preferences.pbh-endpoint-hint",
                    &[("port", &port_val)],
                ))),
        );
        section_card(
            SectionHeaderSpec {
                icon: IconName::Shield,
                title: t.t("preferences.pbh"),
                subtitle: None,
                highlighted: self.highlight_starts_with("preferences.pbh"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    pub(super) fn render_adv_ports(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let port_col = |id: &'static str,
                        label: String,
                        input: &Entity<gpui_kit::component::input::InputState>,
                        min: u16,
                        max: u16| {
            let inp = input.clone();
            let row = h_flex()
                .flex_row_dir(cx)
                .w_full()
                .items_center()
                .gap(gap::PEER)
                .child(control_input(input, palette, cx).flex_1())
                .child(
                    IconBtn::new(id, IconName::Dices)
                        .input_addon()
                        .tooltip(t.t("preferences.randomize-port"))
                        .on_click(cx.listener(move |_, _, w, cx| {
                            let p = random_port_in_range(min, max);
                            set_input_value(&inp, &p.to_string(), w, cx);
                        }))
                        .render(palette),
                );
            field_column(label, None, row.into_any_element(), palette)
        };
        let row = fields_row(cx)
            .child(port_col(
                "roll-bt-port",
                t.t("preferences.bt-port"),
                &self.adv_inputs.bt_port,
                20000,
                24999,
            ))
            .child(port_col(
                "roll-dht-port",
                t.t("preferences.dht-port"),
                &self.adv_inputs.dht_port,
                25000,
                29999,
            ))
            .child(port_col(
                "roll-ed2k-port",
                t.t("preferences.ed2k-port"),
                &self.adv_inputs.ed2k_port,
                30000,
                34999,
            ));
        section_card(
            SectionHeaderSpec {
                icon: IconName::Network,
                title: t.t("preferences.port"),
                subtitle: None,
                highlighted: self.is_highlighted("preferences.port")
                    || self.is_highlighted("preferences.bt-port")
                    || self.is_highlighted("preferences.dht-port"),
                action: None,
            },
            row,
            palette,
            cx,
        )
    }

    pub(super) fn render_adv_protocols(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut body = v_flex().w_full().gap(gap::BOUND);
        for (group, _) in protocol_handlers::PROTOCOL_GROUPS {
            let id = SharedString::from(format!("proto-{group}"));
            let title = t.t(&format!("preferences.protocols-{group}"));
            let Some(checked) = self.default_clients.groups.get(group).copied() else {
                body = body.child(pending_checkbox_row(id, title, palette));
                continue;
            };
            let group_s = group.to_string();
            body = body.child(checkbox_row(
                id,
                title,
                None,
                checked,
                palette,
                cx,
                cx.listener(move |v, val: &bool, w, cx| {
                    v.toggle_protocol_client(group_s.clone(), *val, w, cx);
                }),
            ));
        }
        section_card(
            SectionHeaderSpec {
                icon: IconName::Link,
                title: t.t("preferences.download-protocol"),
                subtitle: Some(t.t("preferences.protocols-default-client")),
                highlighted: self.is_highlighted("preferences.download-protocol"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    pub(super) fn render_adv_user_agent(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut presets = h_flex().flex_row_dir(cx).flex_wrap().gap(gap::PEER);
        for &(id, ua) in UA_PRESETS {
            let label = match id {
                "aria2" => "Aria2",
                "transmission" => "Transmission",
                "chrome" => "Chrome",
                "firefox" => "Firefox",
                _ => "du",
            };
            let ua_s = ua.to_string();
            presets = presets.child(
                UiBtn::new(SharedString::from(format!("ua-preset-{id}")), label)
                    .size(BtnSize::Xs)
                    .on_click(cx.listener(move |v, _, w, cx| {
                        set_textarea_value(&v.adv_inputs.user_agent, &ua_s, w, cx);
                    }))
                    .render(palette, cx),
            );
        }
        let body = v_flex()
            .w_full()
            .gap(gap::PEER)
            .child(
                div()
                    .id("pref-field-UserAgent")
                    .w_full()
                    .child(
                        control_textarea(&self.adv_inputs.user_agent, palette)
                            .aria_label(t.t("preferences.user-agent")),
                    )
                    .test_support(),
            )
            .child(presets);
        section_card(
            SectionHeaderSpec {
                icon: IconName::CircleUser,
                title: t.t("preferences.user-agent"),
                subtitle: Some(t.t("preferences.mock-user-agent")),
                highlighted: self.is_highlighted("preferences.user-agent"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    pub(super) fn render_adv_cookies(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        section_card(
            SectionHeaderSpec {
                icon: IconName::Cookie,
                title: t.t("preferences.cookies"),
                subtitle: Some(t.t("preferences.cookies-tips")),
                highlighted: self.is_highlighted("preferences.cookies"),
                action: None,
            },
            control_input(&self.adv_inputs.load_cookies, palette, cx),
            palette,
            cx,
        )
    }

    fn render_saved_cookie_row(
        &self,
        idx: usize,
        entry: &risuko_core::cookie_ops::CookieEntryView,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let host = entry.host.clone();
        let ts = if entry.imported_at > 0 {
            format_local_datetime_with_secs(entry.imported_at)
        } else {
            "-".to_string()
        };
        h_flex()
            .flex_row_dir(cx)
            .w_full()
            .items_center()
            .px(inset::CONTROL)
            .py(inset::CONTROL)
            .gap(gap::PEER)
            .border_t_1()
            .border_color(palette.border)
            .text_size(sp(11.5))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(mono_font_family())
                    .text_color(palette.text_1)
                    .child(entry.host.clone()),
            )
            .child(
                div()
                    .w(px(90.))
                    .truncate()
                    .text_color(palette.text_2)
                    .child(entry.browser_id.clone()),
            )
            .child(
                div()
                    .w(px(54.))
                    .text_color(palette.text_2)
                    .child(entry.cookie_count.to_string()),
            )
            .child(
                div()
                    .w(px(140.))
                    .truncate()
                    .text_color(palette.text_3)
                    .child(ts),
            )
            .child(
                div().w(px(60.)).child(
                    UiBtn::new(
                        SharedString::from(format!("del-cookie-{idx}")),
                        t.t("preferences.saved-cookies-delete"),
                    )
                    .ghost()
                    .size(BtnSize::Xs)
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.delete_cookie_entry(host.clone(), w, cx);
                    }))
                    .render(palette, cx),
                ),
            )
    }

    pub(super) fn render_adv_saved_cookies(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let clear_btn = (!self.cookie_entries.is_empty()).then(|| {
            UiBtn::new(
                "clear-saved-cookies",
                t.t("preferences.saved-cookies-clear"),
            )
            .ghost()
            .size(BtnSize::Xs)
            .on_click(cx.listener(|v, _, _, cx| {
                v.modal = PrefModal::ConfirmClearCookies;
                cx.notify();
            }))
            .render(palette, cx)
        });
        let body = if self.cookie_entries.is_empty() {
            div()
                .text_size(sp(12.))
                .text_color(palette.text_3)
                .child(t.t("preferences.saved-cookies-empty"))
        } else {
            let mut tbl = v_flex()
                .w_full()
                .rounded(px(6.))
                .border_1()
                .border_color(palette.border)
                .overflow_hidden()
                .child(
                    h_flex()
                        .flex_row_dir(cx)
                        .w_full()
                        .px(inset::CONTROL)
                        .py(inset::CONTROL)
                        .gap(gap::PEER)
                        .bg(palette.surface_2)
                        .text_size(sp(11.))
                        .font_semibold()
                        .text_color(palette.text_2)
                        .child(div().flex_1().child(t.t("preferences.saved-cookies-host")))
                        .child(
                            div()
                                .w(px(90.))
                                .child(t.t("preferences.saved-cookies-browser")),
                        )
                        .child(
                            div()
                                .w(px(54.))
                                .child(t.t("preferences.saved-cookies-count")),
                        )
                        .child(
                            div()
                                .w(px(140.))
                                .child(t.t("preferences.saved-cookies-imported")),
                        )
                        .child(div().w(px(60.))),
                );
            for (idx, entry) in self.cookie_entries.iter().enumerate() {
                tbl = tbl.child(self.render_saved_cookie_row(idx, entry, t, palette, cx));
            }
            tbl
        };
        section_card(
            SectionHeaderSpec {
                icon: IconName::Globe,
                title: t.t("preferences.saved-cookies"),
                subtitle: Some(t.t("preferences.saved-cookies-tips")),
                highlighted: self.is_highlighted("preferences.cookies"),
                action: clear_btn,
            },
            body,
            palette,
            cx,
        )
    }

    pub(super) fn render_adv_netrc(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let body = v_flex()
            .w_full()
            .gap(gap::PEER)
            .child(control_input(&self.adv_inputs.netrc_path, palette, cx))
            .child(self.draft_checkbox_row(
                "cb-no-netrc",
                "no-netrc",
                t.t("preferences.no-netrc"),
                Some(t.t("preferences.no-netrc-tips")),
                palette,
                cx,
            ));
        section_card(
            SectionHeaderSpec {
                icon: IconName::KeyRound,
                title: t.t("preferences.netrc"),
                subtitle: Some(t.t("preferences.netrc-tips")),
                highlighted: self.is_highlighted("preferences.netrc"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    pub(super) fn render_adv_developer(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let default_log_dir = self.core.log_dir.to_string_lossy().to_string();
        let visible_log = if self.draft.log_dir_override.trim().is_empty() {
            default_log_dir.clone()
        } else {
            self.draft.log_dir_override.trim().to_string()
        };
        let open_log = visible_log.clone();
        let log_row = h_flex()
            .flex_row_dir(cx)
            .w_full()
            .h(px(34.))
            .items_center()
            .gap(gap::BOUND)
            .px(inset::WELL)
            .rounded(px(6.))
            .bg(palette.surface_1)
            .border_1()
            .border_color(palette.border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(mono_font_family())
                    .text_size(sp(11.5))
                    .text_color(palette.text_1)
                    .child(visible_log),
            )
            .child(
                IconBtn::new("pick-log-dir", IconName::FolderOpen)
                    .tooltip(t.t("app.browse"))
                    .on_click(cx.listener(|v, _, w, cx| v.pick_log_dir_override(w, cx)))
                    .render(palette),
            )
            .child(
                IconBtn::new("open-log-dir-btn", IconName::ExternalLink)
                    .tooltip(t.t("task.show-in-folder"))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        toast::reveal_folder(&open_log, &v.core.i18n(), w, cx);
                    }))
                    .render_dir(palette, t.is_rtl()),
            );

        let top_row = fields_row(cx)
            .child(field_column(
                t.t("preferences.app-log-path"),
                Some(t.t_args(
                    "preferences.log-dir-override-tips",
                    &[("path", &default_log_dir)],
                )),
                log_row.into_any_element(),
                palette,
            ))
            .child(
                div().w(px(170.)).flex_shrink_0().child(field_column(
                    "Log Level".to_string(),
                    None,
                    control_select(&self.adv_selects.log_level)
                        .id("pref-select-log-level")
                        .into_any_element(),
                    palette,
                )),
            );

        let body = v_flex()
            .w_full()
            .gap(gap::GROUP)
            .child(top_row)
            .child(field_column(
                t.t("preferences.engine-overrides"),
                Some(t.t("preferences.engine-overrides-tips")),
                control_textarea(&self.adv_inputs.engine_overrides, palette).into_any_element(),
                palette,
            ))
            .child(self.render_adv_danger_zone(t, palette, cx));

        section_card(
            SectionHeaderSpec {
                icon: IconName::Code,
                title: t.t("preferences.developer"),
                subtitle: None,
                highlighted: self.is_highlighted("preferences.developer")
                    || self.is_highlighted("preferences.app-log-path")
                    || self.is_highlighted("preferences.engine-overrides")
                    || self.is_highlighted("preferences.session-reset")
                    || self.is_highlighted("preferences.factory-reset"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_adv_danger_zone(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        v_flex()
            .w_full()
            .p(inset::CARD)
            .gap(gap::GROUP)
            .rounded(px(8.))
            .bg(palette.danger_soft.opacity(0.45))
            .border_1()
            .border_color(palette.danger.opacity(0.4))
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .gap(gap::PEER)
                    .text_size(sp(12.))
                    .font_semibold()
                    .text_color(palette.danger)
                    .child(Icon::new(IconName::TriangleAlert).size(px(14.)))
                    .child("Danger Zone"),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(sp(12.5))
                            .text_color(palette.text_1)
                            .child(t.t("preferences.session-reset")),
                    )
                    .child(
                        UiBtn::new("btn-reset-session", t.t("preferences.session-reset"))
                            .size(BtnSize::Sm)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.modal = PrefModal::ConfirmResetSession;
                                cx.notify();
                            }))
                            .render(palette, cx),
                    ),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(sp(12.5))
                            .text_color(palette.text_1)
                            .child(t.t("preferences.factory-reset")),
                    )
                    .child(
                        UiBtn::new("btn-factory-reset", t.t("preferences.factory-reset"))
                            .danger()
                            .size(BtnSize::Sm)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.modal = PrefModal::ConfirmFactoryReset;
                                cx.notify();
                            }))
                            .render(palette, cx),
                    ),
            )
    }

    fn roll_secret(
        &mut self,
        input: &Entity<gpui_kit::component::input::InputState>,
        is_pbh: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let token = random_secret_token();
        input.update(cx, |s, cx| {
            s.set_masked(false, window, cx);
            s.set_value(token, window, cx);
        });
        let seq = if is_pbh {
            self.pbh_reveal_seq = self.pbh_reveal_seq.wrapping_add(1);
            self.pbh_reveal_seq
        } else {
            self.rpc_reveal_seq = self.rpc_reveal_seq.wrapping_add(1);
            self.rpc_reveal_seq
        };
        let input_clone = input.clone();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update_in(cx, |v, w, cx| {
                let current = if is_pbh {
                    v.pbh_reveal_seq
                } else {
                    v.rpc_reveal_seq
                };
                if current == seq {
                    input_clone.update(cx, |s, cx| {
                        s.set_masked(true, w, cx);
                    });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn toggle_protocol_client(
        &mut self,
        group: String,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match protocol_handlers::set_default_client(&group, enabled) {
            Ok(next) => {
                self.default_clients_seq += 1;
                self.default_clients = next;
                let mut off: Vec<String> = self
                    .config
                    .get("default-client-off")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                if enabled {
                    off.retain(|g| g != &group);
                } else if !off.contains(&group) {
                    off.push(group);
                }
                self.save_immediate_patch(json!({ "default-client-off": off }), window, cx);
            }
            Err(err) => {
                let t = self.core.i18n();
                let msg = if err.starts_with("preferences.") {
                    t.t(&err)
                } else {
                    t.t("preferences.protocols-change-failed")
                };
                toast::error(msg, window, cx);
                self.refresh_default_clients(window, cx);
            }
        }
    }

    fn delete_cookie_entry(&mut self, host: String, window: &mut Window, cx: &mut Context<Self>) {
        spawn_core_result(
            &self.core,
            move |c| async move { c.delete_cookie_entry(&host).await },
            window,
            cx,
            |v, res, w, cx| {
                if let Err(e) = res {
                    toast::error(e, w, cx);
                }
                v.load_cookie_entries(w, cx);
            },
        );
    }

    fn pick_log_dir_override(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = prompt_directory(cx);
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(p) = paths.into_iter().next() {
                    let s = p.to_string_lossy().to_string();
                    let _ = this.update(cx, |v, cx| {
                        v.draft.log_dir_override = s;
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }
}
