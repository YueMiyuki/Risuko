use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::InputContentType;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, Context, Div, IntoElement, ParentElement as _, SharedString, Styled as _,
    Window,
};
use risuko_core::engine::usenet::UsenetProviderProfile;
use risuko_core::i18n::I18n;
use risuko_core::preferences::{default_usenet_archive_limits, UsenetArchiveLimits};
use serde_json::{json, Value};

use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{mono_font_family, sp, RisukoPalette};
use crate::ui::toast::{self, spawn_core_result};
use crate::ui::widgets::{narrow_control, pill_badge, BtnSize, IconBtn, ModalFrame, UiBtn};
use crate::ui::{control_input, control_select};

use super::helpers::{
    cfg_bool, cfg_str, field_column, fields_row, format_binary_bytes, now_millis, pref_banner,
    section_card, SectionHeaderSpec, GIB,
};
use super::state::{
    read_usenet_archive_limits, set_input_value, set_select_items_and_value,
    sync_usenet_limit_inputs, usenet_auth_choices, usenet_security_choices, PrefModal,
    UsenetAuthMode, UsenetCleanupMode, UsenetDialogMode, UsenetDialogState, UsenetSecurityMode,
};
use super::PreferencesView;

impl PreferencesView {
    pub(super) fn all_stored_usenet_profiles(&self) -> Vec<UsenetProviderProfile> {
        self.config
            .get("usenet-profiles")
            .and_then(|v| serde_json::from_value::<Vec<UsenetProviderProfile>>(v.clone()).ok())
            .unwrap_or_default()
    }

    pub(super) fn visible_usenet_profiles(&self) -> Vec<UsenetProviderProfile> {
        let mut profiles: Vec<UsenetProviderProfile> = self
            .all_stored_usenet_profiles()
            .into_iter()
            .filter(|p| p.deleted_at.is_none())
            .collect();
        profiles.sort_by(|a, b| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        profiles
    }

    pub(super) fn refresh_usenet_cred_statuses(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ids: Vec<String> = self
            .visible_usenet_profiles()
            .into_iter()
            .map(|p| p.id)
            .collect();
        spawn_core_result(
            &self.core,
            move |c| async move {
                let mut out = Vec::with_capacity(ids.len());
                for id in ids {
                    let st = c.usenet_has_credentials(&id).ok();
                    out.push((id, st));
                }
                Ok::<_, String>(out)
            },
            window,
            cx,
            |v, res, _, cx| {
                if let Ok(entries) = res {
                    v.usenet_cred_status.clear();
                    for (id, st) in entries {
                        v.usenet_cred_status.insert(id, st);
                    }
                    cx.notify();
                }
            },
        );
    }

    pub(super) fn render_usenet_tab(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        vec![
            self.render_usenet_profiles_section(t, palette, cx),
            self.render_usenet_cleanup_section(t, palette, cx),
            self.render_usenet_archive_limits_section(t, palette, cx),
        ]
    }

    fn render_usenet_profiles_section(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let profiles = self.visible_usenet_profiles();
        let add_btn = UiBtn::new("usenet-add-btn", t.t("preferences.usenet-add-profile"))
            .primary()
            .icon(IconName::Plus)
            .size(BtnSize::Sm)
            .on_click(cx.listener(|v, _, w, cx| v.open_create_usenet_profile(w, cx)))
            .render(palette, cx);

        let body = if profiles.is_empty() {
            v_flex()
                .w_full()
                .py(inset::EMPTY)
                .items_center()
                .gap(gap::PEER)
                .child(
                    Icon::new(IconName::ServerOff)
                        .size(px(28.))
                        .text_color(palette.text_3),
                )
                .child(
                    div()
                        .text_size(sp(13.))
                        .font_medium()
                        .text_color(palette.text_1)
                        .child(t.t("preferences.usenet-no-profiles")),
                )
                .child(
                    div()
                        .text_size(sp(12.))
                        .text_color(palette.text_3)
                        .child(paragraph(t.t("preferences.usenet-no-profiles-tips"))),
                )
                .child(
                    UiBtn::new("usenet-empty-add", t.t("preferences.usenet-add-profile"))
                        .icon(IconName::Plus)
                        .size(BtnSize::Sm)
                        .on_click(cx.listener(|v, _, w, cx| v.open_create_usenet_profile(w, cx)))
                        .render(palette, cx),
                )
        } else {
            let mut list = v_flex().w_full().gap(gap::PEER);
            for (idx, p) in profiles.into_iter().enumerate() {
                list = list.child(self.render_usenet_profile_card(idx, p, t, palette, cx));
            }
            list
        };

        section_card(
            SectionHeaderSpec {
                icon: IconName::Radio,
                title: t.t("preferences.usenet-profiles"),
                subtitle: Some(t.t("preferences.usenet-profiles-tips")),
                highlighted: self.is_highlighted("preferences.usenet-profiles"),
                action: Some(add_btn),
            },
            body,
            palette,
            cx,
        )
    }

    fn render_usenet_profile_card(
        &self,
        idx: usize,
        profile: UsenetProviderProfile,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let sec_label = match UsenetSecurityMode::from_str_val(&profile.security_mode) {
            UsenetSecurityMode::ImplicitTls => t.t("preferences.usenet-tls-short"),
            UsenetSecurityMode::StartTls => t.t("preferences.usenet-starttls"),
            UsenetSecurityMode::Plain => t.t("preferences.usenet-plain"),
        };
        let cred_label = match self.usenet_cred_status.get(&profile.id).copied().flatten() {
            Some(true) => t.t("preferences.usenet-credentials-saved"),
            Some(false) => t.t("preferences.usenet-auth-anonymous"),
            None => t.t("preferences.usenet-credentials-unavailable"),
        };
        let testing = self.testing_usenet_id.as_deref() == Some(profile.id.as_str());
        let actions = self.render_usenet_profile_actions(idx, &profile, testing, t, palette, cx);

        h_flex()
            .flex_row_dir(cx)
            .w_full()
            .items_center()
            .gap(gap::GROUP)
            .p(inset::WELL)
            .rounded(px(8.))
            .bg(palette.surface_1)
            .border_1()
            .border_color(palette.border)
            .when(!profile.enabled, |el| el.opacity(0.72))
            .child(
                div()
                    .size(px(34.))
                    .rounded(px(7.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .bg(palette.surface_2)
                    .text_color(palette.text_2)
                    .child(Icon::new(IconName::Server).size(px(16.))),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(gap::BOUND)
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .items_center()
                            .gap(gap::PEER)
                            .child(
                                div()
                                    .text_size(sp(13.))
                                    .font_semibold()
                                    .text_color(palette.text_1)
                                    .child(profile.name.clone()),
                            )
                            .child(pill_badge(sec_label, palette.text_2, palette.surface_2))
                            .when(!profile.enabled, |el| {
                                el.child(pill_badge(
                                    t.t("preferences.usenet-disabled"),
                                    palette.text_3,
                                    palette.surface_2,
                                ))
                            }),
                    )
                    .child(
                        div()
                            .font_family(mono_font_family())
                            .text_size(sp(11.5))
                            .text_color(palette.text_2)
                            .child(format!("{}:{}", profile.host, profile.port)),
                    )
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .flex_wrap()
                            .items_center()
                            .gap(gap::GROUP)
                            .text_size(sp(11.))
                            .text_color(palette.text_3)
                            .child(t.t_args(
                                "preferences.usenet-priority-value",
                                &[("value", &profile.priority.to_string())],
                            ))
                            .child(t.t_args(
                                "preferences.usenet-connections-value",
                                &[("value", &profile.max_connections.to_string())],
                            ))
                            .child(
                                h_flex()
                                    .flex_row_dir(cx)
                                    .items_center()
                                    .gap(gap::BOUND)
                                    .child(Icon::new(IconName::KeyRound).size(px(11.)))
                                    .child(cred_label),
                            ),
                    ),
            )
            .child(actions)
    }

    fn render_usenet_profile_actions(
        &self,
        idx: usize,
        profile: &UsenetProviderProfile,
        testing: bool,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let p_tog_id = profile.id.clone();
        let p_test = profile.clone();
        let p_edit = profile.clone();
        let p_rm = profile.clone();
        h_flex()
            .flex_row_dir(cx)
            .items_center()
            .gap(gap::PEER)
            .child(
                Switch::new(SharedString::from(format!("usenet-en-{idx}")))
                    .checked(profile.enabled)
                    .on_click(cx.listener(move |v, val: &bool, w, cx| {
                        v.set_usenet_profile_enabled(&p_tog_id, *val, w, cx);
                    })),
            )
            .child(
                UiBtn::new(
                    SharedString::from(format!("usenet-test-{idx}")),
                    t.t("preferences.usenet-test"),
                )
                .ghost()
                .icon(IconName::Plug)
                .loading(testing)
                .size(BtnSize::Xs)
                .on_click(cx.listener(move |v, _, w, cx| {
                    v.test_usenet_profile(p_test.clone(), w, cx);
                }))
                .render(palette, cx),
            )
            .child(
                IconBtn::new(
                    SharedString::from(format!("usenet-edit-{idx}")),
                    IconName::Pencil,
                )
                .tooltip(t.t("preferences.usenet-edit"))
                .on_click(cx.listener(move |v, _, w, cx| {
                    v.open_edit_usenet_profile(p_edit.clone(), w, cx);
                }))
                .render(palette),
            )
            .child(
                IconBtn::new(
                    SharedString::from(format!("usenet-rm-{idx}")),
                    IconName::Trash,
                )
                .danger()
                .tooltip(t.t("preferences.usenet-remove"))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.modal = PrefModal::ConfirmRemoveUsenet(p_rm.clone());
                    cx.notify();
                }))
                .render(palette),
            )
    }

    fn render_usenet_cleanup_section(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mode = UsenetCleanupMode::from_config(&cfg_str(
            &self.config,
            "usenet-cleanup-mode",
            "keep-all",
        ));
        let desc = match mode {
            UsenetCleanupMode::KeepAll => t.t("preferences.usenet-cleanup-keep-tips"),
            UsenetCleanupMode::DeletePar2 => t.t("preferences.usenet-cleanup-par2-tips"),
        };
        let body = field_column(
            t.t("preferences.usenet-cleanup-action"),
            Some(desc),
            narrow_control(
                px(280.),
                control_select(&self.adv_selects.usenet_cleanup).id("pref-select-usenet-cleanup"),
                cx,
            ),
            palette,
        );
        section_card(
            SectionHeaderSpec {
                icon: IconName::Archive,
                title: t.t("preferences.usenet-cleanup"),
                subtitle: Some(t.t("preferences.usenet-cleanup-tips")),
                highlighted: self.is_highlighted("preferences.usenet-cleanup"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_usenet_archive_limits_section(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let adjusted = cfg_bool(&self.config, "usenet-limits-adjusted", false);
        let limits = read_usenet_archive_limits(&self.config);
        let hours = ((limits.max_active_seconds as f64 / 3600.0) * 100.0).round() / 100.0;
        let summary1 = t.t_args(
            "preferences.usenet-limits-summary",
            &[
                ("entries", &limits.max_entries.to_string()),
                ("total", &format_binary_bytes(limits.max_expanded_bytes)),
                ("perEntry", &format_binary_bytes(limits.max_entry_bytes)),
            ],
        );
        let summary2 = t.t_args(
            "preferences.usenet-limits-secondary-summary",
            &[
                ("ratio", &limits.max_compression_ratio.to_string()),
                (
                    "reserve",
                    &format_binary_bytes(limits.free_space_reserve_bytes),
                ),
                ("hours", &format!("{hours}")),
            ],
        );

        let mut body = v_flex().w_full().gap(gap::GROUP);
        if adjusted {
            body = body.child(pref_banner(
                IconName::TriangleAlert,
                format!(
                    "{} — {}",
                    t.t("preferences.usenet-limits-adjusted"),
                    t.t("preferences.usenet-limits-adjusted-tips")
                ),
                palette.warning,
                palette.warning_soft,
                cx,
            ));
        }

        body = body.child(
            h_flex()
                .flex_row_dir(cx)
                .w_full()
                .items_center()
                .justify_between()
                .gap(gap::GROUP)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(gap::BOUND)
                        .child(
                            div()
                                .text_size(sp(12.5))
                                .font_medium()
                                .text_color(palette.text_1)
                                .child(t.t("preferences.usenet-desktop-limits")),
                        )
                        .child(
                            div()
                                .text_size(sp(11.5))
                                .text_color(palette.text_3)
                                .child(paragraph(summary1)),
                        )
                        .child(
                            div()
                                .text_size(sp(11.5))
                                .text_color(palette.text_3)
                                .child(paragraph(summary2)),
                        ),
                )
                .child(
                    UiBtn::new(
                        "usenet-toggle-limits",
                        t.t(if self.usenet_limits_expanded {
                            "preferences.usenet-hide-limits"
                        } else {
                            "preferences.usenet-customize-limits"
                        }),
                    )
                    .icon(IconName::SlidersHorizontal)
                    .size(BtnSize::Sm)
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.usenet_limits_expanded = !v.usenet_limits_expanded;
                        if v.usenet_limits_expanded {
                            sync_usenet_limit_inputs(&v.usenet_inputs, &v.config, w, cx);
                        }
                        cx.notify();
                    }))
                    .render(palette, cx),
                ),
        );

        if self.usenet_limits_expanded {
            body = body.child(self.render_usenet_limits_editor(t, palette, cx));
        }

        section_card(
            SectionHeaderSpec {
                icon: IconName::ShieldCheck,
                title: t.t("preferences.usenet-archive-safety"),
                subtitle: Some(t.t("preferences.usenet-limits-defaults")),
                highlighted: self.is_highlighted("preferences.usenet-archive-safety"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_usenet_limits_editor(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        v_flex()
            .w_full()
            .p(inset::WELL)
            .gap(gap::GROUP)
            .rounded(px(8.))
            .bg(palette.surface_1)
            .border_1()
            .border_color(palette.border)
            .child(
                fields_row(cx)
                    .child(field_column(
                        format!(
                            "{} ({})",
                            t.t("preferences.usenet-max-entries"),
                            t.t("preferences.usenet-unit-entries")
                        ),
                        None,
                        control_input(&self.usenet_inputs.limit_max_entries, palette, cx)
                            .into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        format!("{} (GiB)", t.t("preferences.usenet-max-expanded")),
                        None,
                        control_input(&self.usenet_inputs.limit_max_expanded, palette, cx)
                            .into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        format!("{} (GiB)", t.t("preferences.usenet-max-entry")),
                        None,
                        control_input(&self.usenet_inputs.limit_max_entry, palette, cx)
                            .into_any_element(),
                        palette,
                    )),
            )
            .child(
                fields_row(cx)
                    .child(field_column(
                        format!("{} (: 1)", t.t("preferences.usenet-max-ratio")),
                        None,
                        control_input(&self.usenet_inputs.limit_max_ratio, palette, cx)
                            .into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        format!("{} (GiB)", t.t("preferences.usenet-free-space-reserve")),
                        None,
                        control_input(&self.usenet_inputs.limit_free_reserve, palette, cx)
                            .into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        format!(
                            "{} ({})",
                            t.t("preferences.usenet-max-active-time"),
                            t.t("preferences.usenet-unit-hours")
                        ),
                        None,
                        control_input(&self.usenet_inputs.limit_max_hours, palette, cx)
                            .into_any_element(),
                        palette,
                    )),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(gap::GROUP)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(sp(11.))
                            .text_color(palette.text_3)
                            .child(paragraph(t.t("preferences.usenet-limits-hard-cap"))),
                    )
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .gap(gap::PEER)
                            .child(
                                UiBtn::new(
                                    "usenet-restore-limits",
                                    t.t("preferences.usenet-restore-limits"),
                                )
                                .ghost()
                                .icon(IconName::RotateCcw)
                                .size(BtnSize::Sm)
                                .on_click(cx.listener(|v, _, w, cx| v.restore_usenet_limits(w, cx)))
                                .render(palette, cx),
                            )
                            .child(
                                UiBtn::new("usenet-save-limits", t.t("app.save"))
                                    .primary()
                                    .size(BtnSize::Sm)
                                    .on_click(
                                        cx.listener(|v, _, w, cx| v.save_usenet_limits(w, cx)),
                                    )
                                    .render(palette, cx),
                            ),
                    ),
            )
    }

    pub(super) fn render_usenet_profile_modal(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dlg = &self.usenet_dlg;
        let title = t.t(if dlg.mode == UsenetDialogMode::Edit {
            "preferences.usenet-edit-profile"
        } else {
            "preferences.usenet-add-profile"
        });
        let tips = t.t(if self.core.vault.enabled_if_ready().unwrap_or(false) {
            "preferences.usenet-profile-dialog-tips-vault"
        } else {
            "preferences.usenet-profile-dialog-tips"
        });

        let mut body = v_flex()
            .w_full()
            .gap(gap::GROUP)
            .child(
                div()
                    .text_size(sp(12.))
                    .text_color(palette.text_3)
                    .child(paragraph(tips)),
            )
            .child(self.render_usenet_dialog_endpoint_fields(t, palette, cx))
            .child(self.render_usenet_dialog_auth_and_limits(t, palette, cx));

        if let Some(err) = &dlg.error {
            body = body.child(pref_banner(
                IconName::CircleAlert,
                err.clone(),
                palette.danger,
                palette.danger_soft,
                cx,
            ));
        }

        let footer = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(
                UiBtn::new("usenet-dlg-cancel", t.t("app.cancel"))
                    .disabled(dlg.saving)
                    .on_click(cx.listener(|v, _, _, cx| {
                        if !v.usenet_dlg.saving {
                            v.modal = PrefModal::None;
                            cx.notify();
                        }
                    }))
                    .render(palette, cx),
            )
            .child(
                UiBtn::new("usenet-dlg-save", t.t("app.save"))
                    .primary()
                    .loading(dlg.saving)
                    .on_click(cx.listener(|v, _, w, cx| v.save_usenet_profile_dialog(w, cx)))
                    .render(palette, cx),
            );

        ModalFrame::new("usenet-profile-dialog", px(500.), title, body)
            .footer(footer)
            .render(palette, cx)
            .into_any_element()
    }

    fn render_usenet_dialog_endpoint_fields(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        v_flex()
            .w_full()
            .gap(gap::GROUP)
            .child(field_column(
                t.t("preferences.usenet-profile-name"),
                None,
                control_input(&self.usenet_inputs.name, palette, cx).into_any_element(),
                palette,
            ))
            .child(
                fields_row(cx)
                    .child(field_column(
                        t.t("preferences.usenet-profile-host"),
                        None,
                        control_input(&self.usenet_inputs.host, palette, cx).into_any_element(),
                        palette,
                    ))
                    .child(div().w(px(100.)).flex_shrink_0().child(field_column(
                        t.t("preferences.usenet-profile-port"),
                        None,
                        control_input(&self.usenet_inputs.port, palette, cx).into_any_element(),
                        palette,
                    ))),
            )
            .child(
                fields_row(cx)
                    .child(field_column(
                        t.t("preferences.usenet-security"),
                        None,
                        control_select(&self.usenet_inputs.security_select).into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        t.t("preferences.usenet-authentication"),
                        None,
                        control_select(&self.usenet_inputs.auth_select).into_any_element(),
                        palette,
                    )),
            )
    }

    fn render_usenet_dialog_auth_and_limits(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let dlg = &self.usenet_dlg;
        let has_saved_creds = self
            .usenet_cred_status
            .get(&dlg.id)
            .copied()
            .flatten()
            .unwrap_or(false);
        let mut col = v_flex().w_full().gap(gap::GROUP);
        if dlg.auth == UsenetAuthMode::Credentials {
            col = col.child(
                fields_row(cx)
                    .child(field_column(
                        t.t("preferences.usenet-username"),
                        None,
                        control_input(&self.usenet_inputs.username, palette, cx).into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        t.t("preferences.usenet-password"),
                        None,
                        control_input(&self.usenet_inputs.password, palette, cx)
                            .content_type(InputContentType::Password)
                            .mask_toggle()
                            .into_any_element(),
                        palette,
                    )),
            );
            if has_saved_creds {
                col = col.child(
                    h_flex()
                        .flex_row_dir(cx)
                        .items_center()
                        .gap(gap::BOUND)
                        .text_size(sp(11.5))
                        .text_color(palette.text_3)
                        .child(Icon::new(IconName::KeyRound).size(px(12.)))
                        .child(paragraph(t.t("preferences.usenet-credentials-saved-tips"))),
                );
            }
        }
        col = col
            .child(
                fields_row(cx)
                    .child(field_column(
                        t.t("preferences.usenet-priority"),
                        Some(t.t("preferences.usenet-priority-tips")),
                        control_input(&self.usenet_inputs.priority, palette, cx).into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        t.t("preferences.usenet-max-connections"),
                        Some(t.t("preferences.usenet-max-connections-tips")),
                        control_input(&self.usenet_inputs.max_connections, palette, cx)
                            .into_any_element(),
                        palette,
                    )),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        v_flex()
                            .gap(gap::BOUND)
                            .child(
                                div()
                                    .text_size(sp(12.5))
                                    .font_medium()
                                    .text_color(palette.text_1)
                                    .child(t.t("preferences.usenet-enabled")),
                            )
                            .child(
                                div()
                                    .text_size(sp(11.5))
                                    .text_color(palette.text_3)
                                    .child(paragraph(t.t("preferences.usenet-enabled-tips"))),
                            ),
                    )
                    .child(
                        Switch::new("usenet-dlg-enabled")
                            .checked(dlg.enabled)
                            .on_click(cx.listener(|v, val: &bool, _, cx| {
                                v.usenet_dlg.enabled = *val;
                                cx.notify();
                            })),
                    ),
            );
        if dlg.security == UsenetSecurityMode::Plain {
            col = col.child(self.render_usenet_plain_warning(t, palette, cx));
        }
        col
    }

    fn render_usenet_plain_warning(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        v_flex()
            .w_full()
            .p(inset::WELL)
            .gap(gap::BOUND)
            .rounded(px(6.))
            .bg(palette.warning_soft)
            .border_1()
            .border_color(palette.warning.opacity(0.4))
            .child(
                div()
                    .text_size(sp(12.))
                    .font_semibold()
                    .text_color(palette.warning)
                    .child(t.t("preferences.usenet-plain-warning-title")),
            )
            .child(
                div()
                    .text_size(sp(11.5))
                    .text_color(palette.text_2)
                    .child(paragraph(t.t("preferences.usenet-plain-warning"))),
            )
            .child(
                Checkbox::new("usenet-dlg-allow-plain")
                    .checked(self.usenet_dlg.allow_plain)
                    .label(t.t("preferences.usenet-plain-opt-in"))
                    .on_click(cx.listener(|v, val: &bool, _, cx| {
                        v.usenet_dlg.allow_plain = *val;
                        cx.notify();
                    })),
            )
    }

    fn open_create_usenet_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let t = self.core.i18n();
        self.usenet_dlg = UsenetDialogState::default();
        set_input_value(&self.usenet_inputs.name, "", window, cx);
        set_input_value(&self.usenet_inputs.host, "", window, cx);
        set_input_value(&self.usenet_inputs.port, "563", window, cx);
        set_input_value(&self.usenet_inputs.username, "", window, cx);
        set_input_value(&self.usenet_inputs.password, "", window, cx);
        set_input_value(&self.usenet_inputs.priority, "0", window, cx);
        set_input_value(&self.usenet_inputs.max_connections, "4", window, cx);
        set_select_items_and_value(
            &self.usenet_inputs.security_select,
            usenet_security_choices(&t),
            "implicit-tls",
            window,
            cx,
        );
        set_select_items_and_value(
            &self.usenet_inputs.auth_select,
            usenet_auth_choices(&t),
            "credentials",
            window,
            cx,
        );
        self.modal = PrefModal::UsenetProfile;
        cx.notify();
    }

    fn open_edit_usenet_profile(
        &mut self,
        profile: UsenetProviderProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let t = self.core.i18n();
        let sec = UsenetSecurityMode::from_str_val(&profile.security_mode);
        let auth = if self.usenet_cred_status.get(&profile.id).copied().flatten() == Some(false) {
            UsenetAuthMode::Anonymous
        } else {
            UsenetAuthMode::Credentials
        };
        self.usenet_dlg = UsenetDialogState {
            id: profile.id,
            mode: UsenetDialogMode::Edit,
            security: sec,
            auth,
            enabled: profile.enabled,
            allow_plain: profile.allow_plain,
            saving: false,
            error: None,
        };
        set_input_value(&self.usenet_inputs.name, &profile.name, window, cx);
        set_input_value(&self.usenet_inputs.host, &profile.host, window, cx);
        set_input_value(
            &self.usenet_inputs.port,
            &profile.port.to_string(),
            window,
            cx,
        );
        set_input_value(&self.usenet_inputs.username, "", window, cx);
        set_input_value(&self.usenet_inputs.password, "", window, cx);
        set_input_value(
            &self.usenet_inputs.priority,
            &profile.priority.to_string(),
            window,
            cx,
        );
        set_input_value(
            &self.usenet_inputs.max_connections,
            &profile.max_connections.to_string(),
            window,
            cx,
        );
        set_select_items_and_value(
            &self.usenet_inputs.security_select,
            usenet_security_choices(&t),
            sec.as_str(),
            window,
            cx,
        );
        set_select_items_and_value(
            &self.usenet_inputs.auth_select,
            usenet_auth_choices(&t),
            auth.as_str(),
            window,
            cx,
        );
        self.modal = PrefModal::UsenetProfile;
        cx.notify();
    }

    fn validate_usenet_dialog(
        &self,
        cx: &Context<Self>,
    ) -> Result<(UsenetProviderProfile, String, String), String> {
        let t = self.core.i18n();
        let name = self.usenet_inputs.name.read(cx).value().trim().to_string();
        let host = self.usenet_inputs.host.read(cx).value().trim().to_string();
        let port = self
            .usenet_inputs
            .port
            .read(cx)
            .value()
            .trim()
            .parse::<u16>()
            .ok();
        let priority = self
            .usenet_inputs
            .priority
            .read(cx)
            .value()
            .trim()
            .parse::<i32>()
            .ok();
        let max_conns = self
            .usenet_inputs
            .max_connections
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
            .ok();
        let username = self
            .usenet_inputs
            .username
            .read(cx)
            .value()
            .trim()
            .to_string();
        let password = self.usenet_inputs.password.read(cx).value().to_string();

        if name.is_empty() {
            return Err(t.t("preferences.usenet-validation-name"));
        }
        if host.is_empty() {
            return Err(t.t("preferences.usenet-validation-host"));
        }
        if port.is_none_or(|p| p == 0) {
            return Err(t.t("preferences.usenet-validation-port"));
        }
        if self.usenet_dlg.security == UsenetSecurityMode::Plain && !self.usenet_dlg.allow_plain {
            return Err(t.t("preferences.usenet-validation-plain"));
        }
        if priority.is_none_or(|p| !(0..=999).contains(&p)) {
            return Err(t.t("preferences.usenet-validation-priority"));
        }
        if max_conns.is_none_or(|c| !(1..=128).contains(&c)) {
            return Err(t.t("preferences.usenet-validation-connections"));
        }
        if self.usenet_dlg.auth == UsenetAuthMode::Credentials {
            let has_u = !username.is_empty();
            let has_p = !password.is_empty();
            let saved_st = self
                .usenet_cred_status
                .get(&self.usenet_dlg.id)
                .copied()
                .flatten();
            if has_u != has_p {
                return Err(t.t("preferences.usenet-validation-credentials"));
            }
            if !has_u && saved_st != Some(true) {
                if self.usenet_dlg.mode == UsenetDialogMode::Edit && saved_st.is_none() {
                    return Err(t.t("preferences.usenet-validation-credential-status"));
                }
                return Err(t.t("preferences.usenet-validation-credentials"));
            }
        }
        Ok((
            UsenetProviderProfile {
                id: self.usenet_dlg.id.clone(),
                name,
                host,
                port: port.unwrap_or(563),
                security_mode: self.usenet_dlg.security.as_str().to_string(),
                enabled: self.usenet_dlg.enabled,
                priority: priority.unwrap_or(0),
                max_connections: max_conns.unwrap_or(4),
                allow_plain: self.usenet_dlg.security == UsenetSecurityMode::Plain
                    && self.usenet_dlg.allow_plain,
                deleted_at: None,
                updated_at: Some(now_millis()),
            },
            username,
            password,
        ))
    }

    fn save_usenet_profile_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (profile, username, password) = match self.validate_usenet_dialog(cx) {
            Ok(v) => v,
            Err(msg) => {
                self.usenet_dlg.error = Some(msg);
                cx.notify();
                return;
            }
        };
        let stored = self.all_stored_usenet_profiles();
        let mut next = stored.clone();
        let profile_id = profile.id.clone();
        if let Some(pos) = next.iter().position(|p| p.id == profile_id) {
            next[pos] = profile;
        } else {
            next.push(profile);
        }

        let auth = self.usenet_dlg.auth;
        self.usenet_dlg.saving = true;
        self.usenet_dlg.error = None;
        cx.notify();

        spawn_core_result(
            &self.core,
            move |c| async move {
                let next_val = serde_json::to_value(&next).map_err(|e| e.to_string())?;
                c.save_preference(json!({ "usenet-profiles": next_val }), false)
                    .await?;
                let cred_res = match auth {
                    UsenetAuthMode::Anonymous => c.usenet_remove_credentials(&profile_id),
                    UsenetAuthMode::Credentials if !username.is_empty() && !password.is_empty() => {
                        c.usenet_save_credentials(&profile_id, Some(username), Some(password))
                    }
                    UsenetAuthMode::Credentials => Ok(()),
                };
                if let Err(err) = cred_res {
                    if let Ok(rollback) = serde_json::to_value(&stored) {
                        let _ = c
                            .save_preference(json!({ "usenet-profiles": rollback }), false)
                            .await;
                    }
                    return Err(err);
                }
                Ok(auth != UsenetAuthMode::Anonymous)
            },
            window,
            cx,
            |v, res, w, cx| {
                v.usenet_dlg.saving = false;
                match res {
                    Ok(has_creds) => {
                        if let Ok(cfg) = v.core.get_config() {
                            v.config = cfg;
                        }
                        v.usenet_cred_status
                            .insert(v.usenet_dlg.id.clone(), Some(has_creds));
                        v.modal = PrefModal::None;
                        toast::success(v.core.i18n().t("preferences.usenet-profile-saved"), w, cx);
                    }
                    Err(e) => {
                        v.usenet_dlg.error = Some(e);
                    }
                }
                cx.notify();
            },
        );
    }

    fn set_usenet_profile_enabled(
        &mut self,
        id: &str,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = now_millis();
        let next: Vec<UsenetProviderProfile> = self
            .all_stored_usenet_profiles()
            .into_iter()
            .map(|mut p| {
                if p.id == id {
                    p.enabled = enabled;
                    p.updated_at = Some(now);
                }
                p
            })
            .collect();
        if let Ok(val) = serde_json::to_value(next) {
            self.save_immediate_patch(json!({ "usenet-profiles": val }), window, cx);
        }
    }

    fn test_usenet_profile(
        &mut self,
        profile: UsenetProviderProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = profile.name.clone();
        self.testing_usenet_id = Some(profile.id.clone());
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move { c.usenet_test_profile(profile, None).await },
            window,
            cx,
            move |v, res, w, cx| {
                v.testing_usenet_id = None;
                let t = v.core.i18n();
                match res {
                    Ok(_) => toast::success(
                        t.t_args("preferences.usenet-test-success", &[("name", &name)]),
                        w,
                        cx,
                    ),
                    Err(e) => toast::error(
                        t.t_args("preferences.usenet-test-failed", &[("message", &e)]),
                        w,
                        cx,
                    ),
                }
                cx.notify();
            },
        );
    }

    pub(super) fn execute_remove_usenet_profile(
        &mut self,
        profile: UsenetProviderProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = now_millis();
        let stored = self.all_stored_usenet_profiles();
        let id = profile.id;
        let name = profile.name;
        let next: Vec<UsenetProviderProfile> = stored
            .iter()
            .cloned()
            .map(|mut p| {
                if p.id == id {
                    p.enabled = false;
                    p.deleted_at = Some(now);
                    p.updated_at = Some(now);
                }
                p
            })
            .collect();
        let id_c = id.clone();
        spawn_core_result(
            &self.core,
            move |c| async move {
                let next_val = serde_json::to_value(&next).map_err(|e| e.to_string())?;
                c.save_preference(json!({ "usenet-profiles": next_val }), false)
                    .await?;
                if let Err(err) = c.usenet_remove_credentials(&id_c) {
                    if let Ok(rollback) = serde_json::to_value(&stored) {
                        let _ = c
                            .save_preference(json!({ "usenet-profiles": rollback }), false)
                            .await;
                    }
                    return Err(err);
                }
                Ok(())
            },
            window,
            cx,
            move |v, res, w, cx| match res {
                Ok(()) => {
                    if let Ok(cfg) = v.core.get_config() {
                        v.config = cfg;
                    }
                    v.usenet_cred_status.remove(&id);
                    toast::success(
                        v.core
                            .i18n()
                            .t_args("preferences.usenet-profile-removed", &[("name", &name)]),
                        w,
                        cx,
                    );
                    cx.notify();
                }
                Err(e) => toast::error(e, w, cx),
            },
        );
    }

    fn save_usenet_limits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let defaults = default_usenet_archive_limits();
        let max_entries = self
            .usenet_inputs
            .limit_max_entries
            .read(cx)
            .value()
            .trim()
            .parse::<u64>()
            .unwrap_or(defaults.max_entries)
            .clamp(1, defaults.max_entries.saturating_mul(4));
        let max_expanded = ((self
            .usenet_inputs
            .limit_max_expanded
            .read(cx)
            .value()
            .trim()
            .parse::<f64>()
            .unwrap_or(defaults.max_expanded_bytes as f64 / GIB as f64)
            * GIB as f64)
            .round() as u64)
            .clamp(GIB, defaults.max_expanded_bytes.saturating_mul(4));
        let max_entry = ((self
            .usenet_inputs
            .limit_max_entry
            .read(cx)
            .value()
            .trim()
            .parse::<f64>()
            .unwrap_or(defaults.max_entry_bytes as f64 / GIB as f64)
            * GIB as f64)
            .round() as u64)
            .clamp(GIB, defaults.max_entry_bytes.saturating_mul(4));
        let max_ratio = self
            .usenet_inputs
            .limit_max_ratio
            .read(cx)
            .value()
            .trim()
            .parse::<u64>()
            .unwrap_or(defaults.max_compression_ratio)
            .clamp(1, defaults.max_compression_ratio.saturating_mul(4));
        let free_reserve = ((self
            .usenet_inputs
            .limit_free_reserve
            .read(cx)
            .value()
            .trim()
            .parse::<f64>()
            .unwrap_or(defaults.free_space_reserve_bytes as f64 / GIB as f64)
            * GIB as f64)
            .round() as u64)
            .clamp(GIB, defaults.free_space_reserve_bytes.saturating_mul(4));
        let max_secs = ((self
            .usenet_inputs
            .limit_max_hours
            .read(cx)
            .value()
            .trim()
            .parse::<f64>()
            .unwrap_or(defaults.max_active_seconds as f64 / 3600.0)
            * 3600.0)
            .round() as u64)
            .clamp(1800, defaults.max_active_seconds.saturating_mul(4));

        let next = UsenetArchiveLimits {
            max_entries,
            max_expanded_bytes: max_expanded,
            max_entry_bytes: max_entry,
            max_compression_ratio: max_ratio,
            free_space_reserve_bytes: free_reserve,
            max_active_seconds: max_secs,
        };
        if let Ok(val) = serde_json::to_value(next) {
            self.save_immediate_patch(
                json!({
                    "usenet-archive-limits": val,
                    "usenet-limits-adjusted": false,
                }),
                window,
                cx,
            );
        }
    }

    fn restore_usenet_limits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let defaults = default_usenet_archive_limits();
        let Ok(val) = serde_json::to_value(defaults) else {
            return;
        };
        spawn_core_result(
            &self.core,
            move |c| async move {
                c.save_preference(
                    json!({
                        "usenet-archive-limits": val,
                        "usenet-limits-adjusted": false,
                    }),
                    false,
                )
                .await
            },
            window,
            cx,
            |v, res, w, cx| match res {
                Ok(_) => {
                    if let Ok(cfg) = v.core.get_config() {
                        v.config = cfg;
                    }
                    sync_usenet_limit_inputs(&v.usenet_inputs, &v.config, w, cx);
                    toast::success(v.core.i18n().t("preferences.usenet-limits-restored"), w, cx);
                    cx.notify();
                }
                Err(e) => toast::error(e, w, cx),
            },
        );
    }

    pub(super) fn parse_upload_jobs_value(raw: &Value) -> Vec<super::state::UploadJobRow> {
        raw.as_array()
            .map(|arr| {
                arr.iter()
                    .take(20)
                    .map(|j| {
                        let id = j
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let status = j
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("queued")
                            .to_string();
                        let name = j
                            .get("remoteRelative")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .or_else(|| j.get("localPath").and_then(Value::as_str))
                            .unwrap_or("")
                            .to_string();
                        let uploaded = j.get("uploaded").and_then(Value::as_u64).unwrap_or(0);
                        let size = j.get("size").and_then(Value::as_u64).unwrap_or(0);
                        super::state::UploadJobRow {
                            id,
                            status,
                            name,
                            uploaded,
                            size,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}
