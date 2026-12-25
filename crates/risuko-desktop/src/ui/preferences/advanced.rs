use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, Context, Div, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::preferences::{reduce_tracker_string, TRACKER_SOURCE_OPTIONS};
use risuko_core::utils::format::format_local_datetime_with_secs;

use crate::ui::motion::rtl_icon;
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{mono_font_family, sp, RisukoPalette};
use crate::ui::toast::{self, spawn_core, spawn_core_result};
use crate::ui::widgets::{narrow_control, pill_badge, BtnSize, IconBtn, UiBtn};
use crate::ui::{control_input, control_select, control_textarea, prompt_files};

use super::helpers::{
    cfg_u64, checkbox_row, comma_to_lines, field_column, fields_row, lines_to_comma, now_millis,
    section_card, SectionHeaderSpec, PROXY_SCOPES,
};
use super::state::{set_input_value, set_textarea_value, PrefModal, ScriptApprovalNext};
use super::PreferencesView;

impl PreferencesView {
    pub(super) fn render_advanced_tab(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        let mut sections = vec![
            self.render_adv_completion_script(t, palette, cx),
            self.render_adv_proxy(t, palette, cx),
            self.render_adv_doh(t, palette, cx),
            self.render_adv_trackers_and_bt(t, palette, cx),
            self.render_adv_http_reliability(t, palette, cx),
            self.render_adv_storage(t, palette, cx),
            self.render_adv_ed2k(t, palette, cx),
            self.render_adv_ftp_sftp(t, palette, cx),
            self.render_adv_saved_credentials(t, palette, cx),
        ];
        if !crate::shell::os_services::updates_via_package_manager() {
            sections.push(self.render_adv_auto_update(t, palette, cx));
        }
        sections.extend([
            self.render_adv_m3u8(t, palette, cx),
            self.render_adv_media(t, palette, cx),
            self.render_adv_rpc(t, palette, cx),
            self.render_adv_pbh(t, palette, cx),
            self.render_adv_ports(t, palette, cx),
        ]);
        if self.default_clients.supported {
            sections.push(self.render_adv_protocols(t, palette, cx));
        }
        sections.extend([
            self.render_adv_user_agent(t, palette, cx),
            self.render_adv_cookies(t, palette, cx),
            self.render_adv_saved_cookies(t, palette, cx),
            self.render_adv_netrc(t, palette, cx),
            self.render_adv_soulseek(t, palette, cx),
            self.render_adv_developer(t, palette, cx),
        ]);
        sections
    }

    fn render_adv_completion_script(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let enabled = self.draft.flag("completion-script-enabled");
        let mut body = v_flex()
            .w_full()
            .gap(gap::GROUP)
            .child(self.draft_checkbox_row(
                "cb-script-enabled",
                "completion-script-enabled",
                t.t("preferences.completion-script-enabled"),
                Some(t.t("preferences.completion-script-tips")),
                palette,
                cx,
            ));
        if enabled {
            let cmd_row = h_flex()
                .flex_row_dir(cx)
                .w_full()
                .items_center()
                .gap(gap::PEER)
                .child(control_input(&self.adv_inputs.script_cmd, palette, cx).flex_1())
                .child(
                    IconBtn::new("pick-script-cmd", IconName::FolderOpen)
                        .input_addon()
                        .tooltip(t.t("app.browse"))
                        .on_click(cx.listener(|v, _, w, cx| v.pick_script_file(w, cx)))
                        .render(palette),
                );
            let test_btn = UiBtn::new("test-script-btn", t.t("preferences.completion-script-test"))
                .loading(self.script_testing_count > 0)
                .size(BtnSize::Sm)
                .on_click(cx.listener(|v, _, w, cx| v.run_test_completion_script(w, cx)))
                .render(palette, cx);
            body = body
                .child(field_column(
                    t.t("preferences.completion-script-command"),
                    None,
                    cmd_row.into_any_element(),
                    palette,
                ))
                .child(field_column(
                    t.t("preferences.completion-script-args"),
                    Some(t.t("preferences.completion-script-args-tips")),
                    control_input(&self.adv_inputs.script_args, palette, cx).into_any_element(),
                    palette,
                ))
                .child(field_column(
                    t.t("preferences.completion-script-timeout"),
                    None,
                    narrow_control(
                        px(180.),
                        control_input(&self.adv_inputs.script_timeout, palette, cx),
                        cx,
                    ),
                    palette,
                ))
                .child(h_flex().flex_row_dir(cx).child(test_btn))
                .when_some(self.script_test_output.clone(), |el, out| {
                    el.child(
                        div()
                            .w_full()
                            .p(inset::WELL)
                            .rounded(px(6.))
                            .bg(palette.surface_2)
                            .border_1()
                            .border_color(palette.border)
                            .font_family(mono_font_family())
                            .text_size(sp(11.))
                            .text_color(palette.text_1)
                            .child(out),
                    )
                });
        }
        section_card(
            SectionHeaderSpec {
                icon: IconName::Terminal,
                title: t.t("preferences.completion-script"),
                subtitle: None,
                highlighted: self.is_highlighted("preferences.completion-script")
                    || self.is_highlighted("preferences.completion-script-enabled"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_adv_proxy(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let http_on = self.draft.flag("http-proxy-enable");
        let p2p_on = self.draft.flag("p2p-proxy-enable");
        let mut body = v_flex()
            .w_full()
            .gap(gap::GROUP)
            .child(
                div()
                    .text_size(sp(11.5))
                    .font_semibold()
                    .text_color(palette.text_2)
                    .child(t.t("preferences.proxy-http-profile")),
            )
            .child(self.draft_checkbox_row(
                "cb-http-proxy",
                "http-proxy-enable",
                t.t("preferences.enable-proxy"),
                None,
                palette,
                cx,
            ));

        if http_on {
            body = body.child(self.render_adv_http_proxy_fields(t, palette, cx));
        }

        body = body
            .child(div().h(px(1.)).bg(palette.border).my(gap::BOUND))
            .child(
                div()
                    .text_size(sp(11.5))
                    .font_semibold()
                    .text_color(palette.text_2)
                    .child(t.t("preferences.proxy-p2p-profile")),
            )
            .child(self.draft_checkbox_row(
                "cb-p2p-proxy",
                "p2p-proxy-enable",
                t.t("preferences.enable-p2p-proxy"),
                None,
                palette,
                cx,
            ));

        if p2p_on {
            body = body.child(self.render_adv_p2p_proxy_fields(t, palette, cx));
        }

        section_card(
            SectionHeaderSpec {
                icon: IconName::Globe,
                title: t.t("preferences.proxy"),
                subtitle: None,
                highlighted: self.highlight_starts_with("preferences.proxy")
                    || self.is_highlighted("preferences.enable-proxy")
                    || self.is_highlighted("preferences.enable-p2p-proxy"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_adv_http_proxy_fields(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut scopes_col = v_flex().w_full().gap(gap::BOUND).child(
            div()
                .text_size(sp(11.5))
                .font_medium()
                .text_color(palette.text_2)
                .child(t.t("preferences.proxy-scope-label")),
        );
        for scope in PROXY_SCOPES {
            let checked = self.draft.proxy_scopes.contains(scope);
            let scope_s = scope.to_string();
            scopes_col = scopes_col.child(div().w_full().ps(inset::WELL, cx).child(checkbox_row(
                SharedString::from(format!("cb-proxy-scope-{scope}")),
                t.t(&format!("preferences.proxy-scope-{scope}")),
                Some(t.t(&format!("preferences.proxy-scope-{scope}-desc"))),
                checked,
                palette,
                cx,
                cx.listener(move |v, val: &bool, _, cx| {
                    if *val {
                        v.draft.proxy_scopes.insert(scope_s.clone());
                    } else {
                        v.draft.proxy_scopes.remove(&scope_s);
                    }
                    cx.notify();
                }),
            )));
        }
        v_flex()
            .w_full()
            .gap(gap::PEER)
            .child(control_input(
                &self.adv_inputs.http_proxy_server,
                palette,
                cx,
            ))
            .child(control_textarea(
                &self.adv_inputs.http_proxy_bypass,
                palette,
            ))
            .child(scopes_col)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .id("proxy-docs-link")
                    .gap(gap::BOUND)
                    .items_center()
                    .cursor_pointer()
                    .text_size(sp(11.5))
                    .text_color(palette.primary)
                    .on_click(cx.listener(|v, _, w, cx| {
                        toast::open_url(
                            "https://risuko.app/docs/guides/proxy",
                            &v.core.i18n(),
                            w,
                            cx,
                        );
                    }))
                    .child(t.t("preferences.proxy-tips"))
                    .child(rtl_icon(IconName::ExternalLink, t.is_rtl()).size(px(12.))),
            )
    }

    fn render_adv_p2p_proxy_fields(&self, t: &I18n, palette: RisukoPalette, cx: &App) -> Div {
        v_flex()
            .w_full()
            .gap(gap::PEER)
            .child(field_column(
                t.t("preferences.proxy-p2p-tcp-server"),
                None,
                control_input(&self.adv_inputs.p2p_tcp_server, palette, cx).into_any_element(),
                palette,
            ))
            .child(field_column(
                t.t("preferences.proxy-p2p-tcp-bypass"),
                None,
                control_textarea(&self.adv_inputs.p2p_tcp_bypass, palette).into_any_element(),
                palette,
            ))
            .child(field_column(
                t.t("preferences.proxy-p2p-udp-server"),
                None,
                control_input(&self.adv_inputs.p2p_udp_server, palette, cx).into_any_element(),
                palette,
            ))
            .child(field_column(
                t.t("preferences.proxy-p2p-udp-bypass"),
                Some(t.t("preferences.proxy-p2p-udp-tips")),
                control_textarea(&self.adv_inputs.p2p_udp_bypass, palette).into_any_element(),
                palette,
            ))
            .child(
                div()
                    .text_size(sp(11.))
                    .text_color(palette.text_3)
                    .child(paragraph(t.t("preferences.proxy-p2p-tips"))),
            )
    }

    fn render_adv_doh(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let enabled = self.draft.flag("doh-enable");
        let is_custom = self.draft.doh_provider == "custom";
        let mut body = v_flex().w_full().gap(gap::GROUP).child(checkbox_row(
            "sw-doh-enable",
            t.t("preferences.doh-enable"),
            None,
            enabled,
            palette,
            cx,
            cx.listener(|v, val: &bool, _, cx| {
                v.draft.set_flag("doh-enable", *val);
                cx.notify();
            }),
        ));
        if enabled {
            body = body.child(field_column(
                t.t("preferences.doh-provider"),
                None,
                narrow_control(px(260.), control_select(&self.adv_selects.doh_provider), cx),
                palette,
            ));
            if is_custom {
                body = body.child(field_column(
                    t.t("preferences.doh-url"),
                    None,
                    control_input(&self.adv_inputs.doh_url, palette, cx).into_any_element(),
                    palette,
                ));
            }
            body = body
                .child(field_column(
                    t.t("preferences.doh-bootstrap"),
                    None,
                    control_input(&self.adv_inputs.doh_bootstrap, palette, cx).into_any_element(),
                    palette,
                ))
                .child(self.draft_checkbox_row(
                    "cb-doh-fallback",
                    "doh-fallback",
                    t.t("preferences.doh-fallback"),
                    Some(t.t("preferences.doh-fallback-tips")),
                    palette,
                    cx,
                ));
        }
        section_card(
            SectionHeaderSpec {
                icon: IconName::Globe,
                title: t.t("preferences.doh"),
                subtitle: Some(t.t("preferences.doh-tips")),
                highlighted: self.is_highlighted("preferences.doh")
                    || self.is_highlighted("preferences.doh-enable")
                    || self.is_highlighted("preferences.doh-provider"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_adv_trackers_and_bt(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let body =
            v_flex()
                .w_full()
                .gap(gap::GROUP)
                .child(self.render_tracker_source_picker(t, palette, cx))
                .child(control_textarea(&self.adv_inputs.bt_tracker, palette))
                .child(self.render_tracker_links(t, palette, cx))
                .child(self.draft_checkbox_row(
                    "cb-auto-sync-tracker",
                    "auto-sync-tracker",
                    t.t("preferences.auto-sync-tracker"),
                    (self.draft.last_sync_tracker_time > 0).then(|| {
                        format_local_datetime_with_secs(self.draft.last_sync_tracker_time)
                    }),
                    palette,
                    cx,
                ))
                .child(div().h(px(1.)).bg(palette.border).my(gap::BOUND))
                .child(self.render_adv_bt_tuning_fields(t, palette, cx));

        section_card(
            SectionHeaderSpec {
                icon: IconName::Radio,
                title: t.t("preferences.bt-tracker"),
                subtitle: None,
                highlighted: self.is_highlighted("preferences.bt-tracker")
                    || self.is_highlighted("preferences.auto-sync-tracker")
                    || (self.highlight_starts_with("preferences.bt-")
                        && !self.is_highlighted("preferences.bt-port")),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_tracker_source_picker(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut tags = h_flex()
            .flex_row_dir(cx)
            .flex_1()
            .flex_wrap()
            .gap(gap::BOUND);
        if self.draft.tracker_sources.is_empty() {
            tags = tags.child(
                div()
                    .text_size(sp(12.))
                    .text_color(palette.text_3)
                    .child(t.t("preferences.bt-tracker-source-placeholder")),
            );
        } else {
            for (idx, url) in self.draft.tracker_sources.iter().enumerate() {
                let label = TRACKER_SOURCE_OPTIONS
                    .iter()
                    .find(|o| o.url == url)
                    .map(|o| {
                        if o.cdn {
                            format!("{} (CDN)", o.label)
                        } else {
                            o.label.to_string()
                        }
                    })
                    .unwrap_or_else(|| url.clone());
                let url_rm = url.clone();
                tags = tags.child(
                    h_flex()
                        .flex_row_dir(cx)
                        .gap(gap::BOUND)
                        .px(inset::CONTROL)
                        .py(inset::CHIP)
                        .rounded(px(4.))
                        .bg(palette.surface_2)
                        .border_1()
                        .border_color(palette.border)
                        .text_size(sp(11.))
                        .text_color(palette.text_1)
                        .child(label)
                        .child(
                            div()
                                .id(SharedString::from(format!("tr-rm-{idx}")))
                                .cursor_pointer()
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.draft.tracker_sources.retain(|u| u != &url_rm);
                                    cx.notify();
                                }))
                                .child(Icon::new(IconName::X).size(px(11.))),
                        ),
                );
            }
        }
        let picker_toggle = h_flex()
            .flex_row_dir(cx)
            .id("tracker-source-toggle")
            .test_support()
            .flex_1()
            .min_h(px(34.))
            .px(inset::CONTROL)
            .py(inset::CHIP)
            .rounded(px(6.))
            .bg(palette.surface_1)
            .border_1()
            .border_color(palette.border)
            .items_center()
            .gap(gap::PEER)
            .cursor_pointer()
            .on_click(cx.listener(|v, _, _, cx| {
                v.tracker_picker_open = !v.tracker_picker_open;
                cx.notify();
            }))
            .child(tags)
            .child(
                Icon::new(if self.tracker_picker_open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                })
                .size(px(14.))
                .text_color(palette.text_3),
            );
        let sync_btn = UiBtn::new("sync-trackers-now", t.t("preferences.sync-tracker-tips"))
            .icon(IconName::RefreshCw)
            .loading(self.tracker_syncing_count > 0)
            .size(BtnSize::Sm)
            .height_px(34.)
            .on_click(cx.listener(|v, _, w, cx| v.sync_trackers_now(w, cx)))
            .render(palette, cx);
        let mut wrap = v_flex().w_full().gap(gap::PEER).child(
            h_flex()
                .flex_row_dir(cx)
                .w_full()
                .items_center()
                .gap(gap::PEER)
                .child(picker_toggle)
                .child(sync_btn),
        );
        if self.tracker_picker_open {
            wrap = wrap.child(self.render_tracker_source_options_list(palette, cx));
        }
        wrap
    }

    fn render_tracker_source_options_list(
        &self,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut box_el = v_flex()
            .w_full()
            .p(inset::CONTROL)
            .gap(gap::BOUND)
            .rounded(px(6.))
            .bg(palette.surface_1)
            .border_1()
            .border_color(palette.border);
        let mut last_group = "";
        for (idx, opt) in TRACKER_SOURCE_OPTIONS.iter().enumerate() {
            if opt.group != last_group {
                last_group = opt.group;
                box_el = box_el.child(
                    div()
                        .pt(gap::BOUND)
                        .text_size(sp(11.))
                        .font_semibold()
                        .text_color(palette.text_3)
                        .child(opt.group),
                );
            }
            let selected = self.draft.tracker_sources.iter().any(|u| u == opt.url);
            let url_s = opt.url.to_string();
            box_el = box_el.child(
                h_flex()
                    .flex_row_dir(cx)
                    .id(SharedString::from(format!("tr-opt-{idx}")))
                    .test_support()
                    .w_full()
                    .items_center()
                    .gap(gap::PEER)
                    .px(inset::CONTROL)
                    .py(inset::CHIP)
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(|s| s.bg(palette.surface_2))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(pos) = v.draft.tracker_sources.iter().position(|u| u == &url_s)
                        {
                            v.draft.tracker_sources.remove(pos);
                        } else {
                            v.draft.tracker_sources.push(url_s.clone());
                        }
                        cx.notify();
                    }))
                    .child(
                        Checkbox::new(SharedString::from(format!("tr-cb-{idx}"))).checked(selected),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(sp(12.))
                            .text_color(palette.text_1)
                            .child(opt.label),
                    )
                    .when(opt.cdn, |el| {
                        el.child(pill_badge("CDN", palette.primary, palette.primary_soft))
                    }),
            );
        }
        box_el
    }

    fn render_tracker_links(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .items_center()
            .gap(gap::PEER)
            .text_size(sp(11.))
            .text_color(palette.text_3)
            .child(t.t("preferences.bt-tracker-tips"))
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .id("link-ngosang")
                    .gap(gap::BOUND)
                    .items_center()
                    .cursor_pointer()
                    .text_color(palette.primary)
                    .on_click(cx.listener(|v, _, w, cx| {
                        toast::open_url(
                            "https://github.com/ngosang/trackerslist",
                            &v.core.i18n(),
                            w,
                            cx,
                        );
                    }))
                    .child("ngosang/trackerslist")
                    .child(rtl_icon(IconName::ExternalLink, t.is_rtl()).size(px(11.))),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .id("link-xiu2")
                    .gap(gap::BOUND)
                    .items_center()
                    .cursor_pointer()
                    .text_color(palette.primary)
                    .on_click(cx.listener(|v, _, w, cx| {
                        toast::open_url(
                            "https://github.com/XIU2/TrackersListCollection",
                            &v.core.i18n(),
                            w,
                            cx,
                        );
                    }))
                    .child("XIU2/TrackersListCollection")
                    .child(rtl_icon(IconName::ExternalLink, t.is_rtl()).size(px(11.))),
            )
    }

    fn render_adv_bt_tuning_fields(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let ban_corrupt = self.draft.flag("bt-ban-corrupt-peers");
        let mut col = v_flex()
            .w_full()
            .gap(gap::GROUP)
            .child(
                fields_row(cx)
                    .child(
                        field_column(
                            t.t("preferences.bt-max-peers-per-torrent"),
                            Some(t.t("preferences.bt-max-peers-per-torrent-tips")),
                            control_input(&self.adv_inputs.bt_max_peers, palette, cx)
                                .into_any_element(),
                            palette,
                        )
                        .id("pref-bt-max-peers")
                        .test_support(),
                    )
                    .child(
                        field_column(
                            t.t("preferences.bt-max-outstanding-per-peer"),
                            Some(t.t("preferences.bt-max-outstanding-per-peer-tips")),
                            control_input(&self.adv_inputs.bt_max_outstanding, palette, cx)
                                .into_any_element(),
                            palette,
                        )
                        .id("pref-bt-max-outstanding")
                        .test_support(),
                    ),
            )
            .child(
                fields_row(cx)
                    .child(field_column(
                        t.t("preferences.bt-max-connections"),
                        Some(t.t("preferences.bt-max-connections-tips")),
                        control_input(&self.adv_inputs.bt_max_connections, palette, cx)
                            .into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        t.t("preferences.bt-upnp-lease"),
                        Some(t.t("preferences.bt-upnp-lease-tips")),
                        control_input(&self.adv_inputs.bt_upnp_lease, palette, cx)
                            .into_any_element(),
                        palette,
                    )),
            )
            .child(self.draft_checkbox_row(
                "cb-bt-ban-corrupt",
                "bt-ban-corrupt-peers",
                t.t("preferences.bt-ban-corrupt-peers"),
                Some(t.t("preferences.bt-ban-corrupt-peers-tips")),
                palette,
                cx,
            ));
        if ban_corrupt {
            col = col.child(field_column(
                t.t("preferences.bt-ban-corrupt-strikes"),
                Some(t.t("preferences.bt-ban-corrupt-strikes-tips")),
                narrow_control(
                    px(180.),
                    control_input(&self.adv_inputs.bt_ban_strikes, palette, cx),
                    cx,
                ),
                palette,
            ));
        }
        col.child(self.draft_checkbox_row(
            "cb-bt-upnp",
            "bt-enable-upnp",
            t.t("preferences.bt-enable-upnp"),
            Some(t.t("preferences.bt-enable-upnp-tips")),
            palette,
            cx,
        ))
        .child(self.draft_checkbox_row(
            "cb-bt-lsd",
            "bt-enable-lsd",
            t.t("preferences.bt-enable-lsd"),
            Some(t.t("preferences.bt-enable-lsd-tips")),
            palette,
            cx,
        ))
        .child(self.draft_checkbox_row(
            "cb-bt-subfolder",
            "bt-create-subfolder",
            t.t("preferences.bt-create-subfolder"),
            Some(t.t("preferences.bt-create-subfolder-tips")),
            palette,
            cx,
        ))
        .child(field_column(
            t.t("preferences.bt-encryption-policy"),
            Some(t.t("preferences.bt-encryption-policy-tips")),
            narrow_control(
                px(220.),
                control_select(&self.adv_selects.bt_encryption),
                cx,
            ),
            palette,
        ))
        .child(self.draft_checkbox_row(
            "cb-bt-listen-v6",
            "bt-listen-v6",
            t.t("preferences.bt-listen-v6"),
            Some(t.t("preferences.bt-listen-v6-tips")),
            palette,
            cx,
        ))
    }

    fn render_adv_http_reliability(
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
                        format!(
                            "{} ({})",
                            t.t("preferences.connect-timeout"),
                            t.t("preferences.unit-seconds")
                        ),
                        None,
                        control_input(&self.adv_inputs.connect_timeout, palette, cx)
                            .into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        format!(
                            "{} ({})",
                            t.t("preferences.nzb-body-timeout"),
                            t.t("preferences.unit-seconds")
                        ),
                        None,
                        control_input(&self.adv_inputs.nzb_body_timeout, palette, cx)
                            .into_any_element(),
                        palette,
                    )),
            )
            .child(
                fields_row(cx)
                    .child(field_column(
                        format!(
                            "{} ({})",
                            t.t("preferences.lowest-speed-limit"),
                            t.t("preferences.unit-kib-per-sec")
                        ),
                        None,
                        control_input(&self.adv_inputs.lowest_speed_limit, palette, cx)
                            .into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        format!(
                            "{} ({})",
                            t.t("preferences.lowest-speed-limit-timeout"),
                            t.t("preferences.unit-seconds")
                        ),
                        None,
                        control_input(&self.adv_inputs.lowest_speed_timeout, palette, cx)
                            .into_any_element(),
                        palette,
                    )),
            )
            .child(field_column(
                t.t("preferences.uri-selector"),
                Some(t.t("preferences.lowest-speed-limit-help")),
                narrow_control(px(240.), control_select(&self.adv_selects.uri_selector), cx),
                palette,
            ))
            .child(self.draft_checkbox_row(
                "cb-send-auth-mirrors",
                "send-auth-to-all-mirrors",
                t.t("preferences.send-auth-to-all-mirrors"),
                Some(t.t("preferences.send-auth-to-all-mirrors-tips")),
                palette,
                cx,
            ));

        section_card(
            SectionHeaderSpec {
                icon: IconName::Globe,
                title: t.t("preferences.http-reliability"),
                subtitle: Some(t.t("preferences.http-reliability-tips")),
                highlighted: self.is_highlighted("preferences.http-reliability")
                    || self.is_highlighted("preferences.connect-timeout")
                    || self.is_highlighted("preferences.nzb-body-timeout")
                    || self.is_highlighted("preferences.lowest-speed-limit")
                    || self.is_highlighted("preferences.lowest-speed-limit-timeout")
                    || self.is_highlighted("preferences.uri-selector")
                    || self.is_highlighted("preferences.send-auth-to-all-mirrors"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_adv_storage(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let body = field_column(
            t.t("preferences.file-allocation"),
            Some(t.t("preferences.file-allocation-tips")),
            narrow_control(
                px(240.),
                control_select(&self.adv_selects.file_allocation),
                cx,
            ),
            palette,
        );
        section_card(
            SectionHeaderSpec {
                icon: IconName::FileText,
                title: t.t("preferences.storage"),
                subtitle: Some(t.t("preferences.storage-tips")),
                highlighted: self.is_highlighted("preferences.storage")
                    || self.is_highlighted("preferences.file-allocation"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn pick_script_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = prompt_files(false, cx);
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(p) = paths.into_iter().next() {
                    let s = p.to_string_lossy().to_string();
                    let _ = this.update_in(cx, |v, w, cx| {
                        set_input_value(&v.adv_inputs.script_cmd, &s, w, cx);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn run_test_completion_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cmd = self
            .adv_inputs
            .script_cmd
            .read(cx)
            .value()
            .trim()
            .to_string();
        let t = self.core.i18n();
        if cmd.is_empty() {
            toast::error(t.t("preferences.completion-script-empty"), window, cx);
            return;
        }
        let args = self.adv_inputs.script_args.read(cx).value().to_string();
        let timeout_ms = self
            .adv_inputs
            .script_timeout
            .read(cx)
            .value()
            .trim()
            .parse::<u64>()
            .unwrap_or(30_000)
            .clamp(1_000, 300_000);
        let cmd_check = cmd.clone();
        let args_check = args.clone();
        spawn_core_result(
            &self.core,
            move |c| async move {
                Ok::<bool, String>(
                    c.is_completion_script_approved(&cmd_check, &args_check)
                        .await,
                )
            },
            window,
            cx,
            move |v, res, w, cx| {
                if res.unwrap_or(false) {
                    v.execute_test_completion_script(cmd, args, timeout_ms, w, cx);
                } else {
                    v.modal = PrefModal::ApproveCompletionScript {
                        command: cmd,
                        args,
                        next: ScriptApprovalNext::RunTest { timeout_ms },
                    };
                    cx.notify();
                }
            },
        );
    }

    pub(super) fn execute_test_completion_script(
        &mut self,
        cmd: String,
        args: String,
        timeout_ms: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.script_testing_count = self.script_testing_count.saturating_add(1);
        self.script_test_output = None;
        cx.notify();
        spawn_core(
            &self.core,
            move |c| async move {
                c.test_completion_script(&cmd, &args, Some(timeout_ms))
                    .await
            },
            window,
            cx,
            |v, res, w, cx| {
                v.script_testing_count = v.script_testing_count.saturating_sub(1);
                let t = v.core.i18n();
                match res {
                    Ok(r) => {
                        let code = r
                            .exit_code
                            .map_or_else(|| "n/a".to_string(), |c| c.to_string());
                        let mut lines = vec![format!(
                            "exit={code} duration={}ms timed_out={}",
                            r.duration_ms, r.timed_out
                        )];
                        if let Some(m) = r.message {
                            lines.push(format!("message: {m}"));
                        }
                        if !r.stdout.is_empty() {
                            lines.push(format!("stdout:\n{}", r.stdout));
                        }
                        if !r.stderr.is_empty() {
                            lines.push(format!("stderr:\n{}", r.stderr));
                        }
                        v.script_test_output = Some(lines.join("\n"));
                        if r.success {
                            toast::success(t.t("preferences.completion-script-test-ok"), w, cx);
                        } else {
                            toast::error(t.t("preferences.completion-script-test-fail"), w, cx);
                        }
                    }
                    Err(e) => {
                        v.script_test_output = Some(e);
                        toast::error(t.t("preferences.completion-script-test-fail"), w, cx);
                    }
                }
                cx.notify();
            },
        );
    }

    fn sync_trackers_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tracker_syncing_count > 0 {
            return;
        }
        let sources = self.draft.tracker_sources.clone();
        if sources.is_empty() {
            toast::warning(
                self.core
                    .i18n()
                    .t("preferences.bt-tracker-source-placeholder"),
                window,
                cx,
            );
            return;
        }
        self.tracker_syncing_count = self.tracker_syncing_count.saturating_add(1);
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move {
                let list = c.sync_trackers(sources.clone()).await?;
                let _ = c
                    .save_preference(serde_json::json!({ "tracker-source": sources }), false)
                    .await;
                Ok::<String, String>(list)
            },
            window,
            cx,
            |v, res, w, cx| {
                v.tracker_syncing_count = v.tracker_syncing_count.saturating_sub(1);
                match res {
                    Ok(list) => {
                        if let Ok(cfg) = v.core.get_config() {
                            v.config = cfg;
                        }
                        let ts = cfg_u64(&v.config, "last-sync-tracker-time", now_millis());
                        v.draft.last_sync_tracker_time = ts;
                        set_textarea_value(&v.adv_inputs.bt_tracker, &comma_to_lines(&list), w, cx);
                        let reduced = reduce_tracker_string(&lines_to_comma(
                            &v.adv_inputs.bt_tracker.read(cx).value(),
                        ));
                        v.original_snapshot
                            .insert("bt-tracker".to_string(), serde_json::json!(reduced));
                        v.original_snapshot.insert(
                            "tracker-source".to_string(),
                            serde_json::json!(v.draft.tracker_sources),
                        );
                        v.original_snapshot
                            .insert("last-sync-tracker-time".to_string(), serde_json::json!(ts));
                        toast::success(v.core.i18n().t("preferences.save-success-message"), w, cx);
                    }
                    Err(e) => toast::error(e, w, cx),
                }
                cx.notify();
            },
        );
    }
}
