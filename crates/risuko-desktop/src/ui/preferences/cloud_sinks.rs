use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::InputContentType;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, Context, Div, IntoElement, ParentElement as _, SharedString, Styled as _,
    Window,
};
use risuko_core::engine::upload::{
    FtpConfig, RuleMatch, S3Config, SftpConfig, SinkConfig, UploadRule, UploadSinkRecord,
    WebdavConfig,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::bytes_to_size;
use risuko_core::utils::saved_login::{same_login_server, saved_logins};

use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{mono_font_family, sp, RisukoPalette};
use crate::ui::toast::{self, spawn_core, spawn_core_result};
use crate::ui::widgets::{chip_btn, pill_badge, BtnSize, IconBtn, ModalFrame, UiBtn};
use crate::ui::{control_input, control_select, control_textarea, Choice};

use super::helpers::{
    field_column, fields_row, now_millis, parse_extensions, pref_banner, rule_meta,
    same_sink_server, secret_missing, section_card, sink_meta, sink_protocol_badge,
    SectionHeaderSpec, FILE_CATEGORIES, MIB, TASK_KIND_OPTIONS,
};
use super::state::{
    post_action_choices, set_input_value, set_select_items_and_value, set_textarea_value,
    sink_protocol_choices, PostActionChoice, PrefModal, RuleDialogState, SinkDialogState,
    SinkProtocol, UploadJobRow,
};
use super::PreferencesView;

impl PreferencesView {
    pub(super) fn refresh_cloud_sinks_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        spawn_core(
            &self.core,
            |c| async move {
                let sinks = c.list_upload_sinks().await;
                let default_id = c.get_default_upload_sink().await;
                let rules = c.list_upload_rules().await;
                let jobs = c.list_upload_jobs().await;
                (sinks, default_id, rules, jobs)
            },
            window,
            cx,
            |v, res, window, cx| {
                if let Ok(data) = res {
                    v.apply_cloud_sinks_data(data, window, cx);
                }
            },
        );
    }

    pub(super) fn apply_cloud_sinks_data(
        &mut self,
        (sinks, default_id, rules, jobs): (
            Vec<UploadSinkRecord>,
            Option<String>,
            Vec<UploadRule>,
            serde_json::Value,
        ),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sinks = sinks;
        self.default_sink_id = default_id;
        self.upload_rules = rules;
        self.upload_jobs = Self::parse_upload_jobs_value(&jobs);
        self.ensure_upload_jobs_poll(window, cx);
        cx.notify();
    }

    pub(super) fn render_cloud_sinks_tab(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        vec![
            self.render_sinks_section(t, palette, cx),
            self.render_rules_section(t, palette, cx),
            self.render_jobs_section(t, palette, cx),
        ]
    }

    fn render_sinks_section(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let add_btn = UiBtn::new("sink-add-btn", t.t("cloudSinks.addSink"))
            .primary()
            .icon(IconName::Plus)
            .size(BtnSize::Sm)
            .on_click(cx.listener(|v, _, w, cx| v.open_create_sink(w, cx)))
            .render(palette, cx);

        let body = if self.sinks.is_empty() {
            v_flex()
                .w_full()
                .py(inset::EMPTY)
                .items_center()
                .gap(gap::PEER)
                .child(
                    Icon::new(IconName::CloudOff)
                        .size(px(28.))
                        .text_color(palette.text_3),
                )
                .child(
                    div()
                        .text_size(sp(13.))
                        .font_medium()
                        .text_color(palette.text_1)
                        .child(t.t("cloudSinks.empty")),
                )
                .child(
                    div()
                        .text_size(sp(12.))
                        .text_color(palette.text_3)
                        .child(t.t("cloudSinks.emptyHint")),
                )
        } else {
            let mut list = v_flex().w_full().gap(gap::PEER);
            for (idx, sink) in self.sinks.iter().enumerate() {
                list = list.child(self.render_sink_card(idx, sink, t, palette, cx));
            }
            list
        };

        section_card(
            SectionHeaderSpec {
                icon: IconName::Cloud,
                title: t.t("cloudSinks.sinks"),
                subtitle: Some(t.t("cloudSinks.sinksHint")),
                highlighted: self.is_highlighted("cloudSinks.sinks"),
                action: Some(add_btn),
            },
            body,
            palette,
            cx,
        )
    }

    fn render_sink_card(
        &self,
        idx: usize,
        sink: &UploadSinkRecord,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_default = self.default_sink_id.as_deref() == Some(sink.id.as_str());
        let testing = self.testing_sink_id.as_deref() == Some(sink.id.as_str());
        let (badge, icon) = sink_protocol_badge(&sink.config);
        let label = if sink.label.is_empty() {
            sink.id.clone()
        } else {
            sink.label.clone()
        };
        let meta = sink_meta(sink);
        let id_test = sink.id.clone();
        let id_def = sink.id.clone();
        let sink_edit = sink.clone();
        let sink_rm = sink.clone();
        let actions = self.render_sink_card_actions(
            idx,
            SinkCardActions {
                id_test,
                id_def,
                sink_edit,
                sink_rm,
                is_default,
                testing,
            },
            t,
            palette,
            cx,
        );

        h_flex()
            .flex_row_dir(cx)
            .w_full()
            .items_center()
            .gap(gap::GROUP)
            .p(inset::WELL)
            .rounded(px(8.))
            .bg(palette.surface_1)
            .border_1()
            .border_color(if is_default {
                palette.primary_selected_border
            } else {
                palette.border
            })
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
                    .child(Icon::new(icon).size(px(16.))),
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
                                    .child(label),
                            )
                            .child(pill_badge(badge, palette.text_2, palette.surface_2))
                            .when(is_default, |el| {
                                el.child(pill_badge(
                                    t.t("cloudSinks.defaultBadge"),
                                    palette.primary,
                                    palette.primary_soft,
                                ))
                            }),
                    )
                    .child(
                        div()
                            .truncate()
                            .font_family(mono_font_family())
                            .text_size(sp(11.5))
                            .text_color(palette.text_3)
                            .child(meta),
                    ),
            )
            .child(actions)
    }

    fn render_sink_card_actions(
        &self,
        idx: usize,
        act: SinkCardActions,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let SinkCardActions {
            id_test,
            id_def,
            sink_edit,
            sink_rm,
            is_default,
            testing,
        } = act;
        h_flex()
            .flex_row_dir(cx)
            .items_center()
            .gap(gap::BOUND)
            .child(
                UiBtn::new(
                    SharedString::from(format!("sink-test-{idx}")),
                    t.t("cloudSinks.test"),
                )
                .ghost()
                .icon(IconName::Plug)
                .loading(testing)
                .size(BtnSize::Xs)
                .on_click(cx.listener(move |v, _, w, cx| v.test_sink(id_test.clone(), w, cx)))
                .render(palette, cx),
            )
            .when(!is_default, |el| {
                el.child(
                    UiBtn::new(
                        SharedString::from(format!("sink-def-{idx}")),
                        t.t("cloudSinks.makeDefault"),
                    )
                    .ghost()
                    .icon(IconName::Star)
                    .size(BtnSize::Xs)
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.set_default_sink(id_def.clone(), w, cx);
                    }))
                    .render(palette, cx),
                )
            })
            .child(
                UiBtn::new(
                    SharedString::from(format!("sink-edit-{idx}")),
                    t.t("cloudSinks.edit"),
                )
                .ghost()
                .icon(IconName::Pencil)
                .size(BtnSize::Xs)
                .on_click(cx.listener(move |v, _, w, cx| {
                    v.open_edit_sink(sink_edit.clone(), w, cx);
                }))
                .render(palette, cx),
            )
            .child(
                IconBtn::new(
                    SharedString::from(format!("sink-rm-{idx}")),
                    IconName::Trash,
                )
                .danger()
                .tooltip(t.t("cloudSinks.delete"))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.modal = PrefModal::ConfirmRemoveSink(sink_rm.clone());
                    cx.notify();
                }))
                .render(palette),
            )
    }

    fn render_rule_chip_pickers(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> (Div, Div) {
        let mut cats_row = h_flex().flex_row_dir(cx).flex_wrap().gap(gap::PEER);
        for cat in FILE_CATEGORIES {
            let active = self.rule_dlg.categories.contains(cat);
            let cat_s = cat.to_string();
            cats_row = cats_row.child(chip_btn(
                SharedString::from(format!("rcat-{cat}")),
                t.t(&format!("cloudSinks.cat_{cat}")),
                active,
                false,
                palette,
                cx.listener(move |v, _, _, cx| {
                    if !v.rule_dlg.categories.remove(&cat_s) {
                        v.rule_dlg.categories.insert(cat_s.clone());
                    }
                    cx.notify();
                }),
            ));
        }
        let mut kinds_row = h_flex().flex_row_dir(cx).flex_wrap().gap(gap::PEER);
        for kind in TASK_KIND_OPTIONS {
            let active = self.rule_dlg.task_kinds.contains(kind);
            let kind_s = kind.to_string();
            kinds_row = kinds_row.child(chip_btn(
                SharedString::from(format!("rkind-{kind}")),
                kind.to_ascii_uppercase(),
                active,
                false,
                palette,
                cx.listener(move |v, _, _, cx| {
                    if !v.rule_dlg.task_kinds.remove(&kind_s) {
                        v.rule_dlg.task_kinds.insert(kind_s.clone());
                    }
                    cx.notify();
                }),
            ));
        }
        (cats_row, kinds_row)
    }

    fn render_rules_section(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let no_sinks = self.sinks.is_empty();
        let add_btn = UiBtn::new("rule-add-btn", t.t("cloudSinks.addRule"))
            .primary()
            .icon(IconName::Plus)
            .size(BtnSize::Sm)
            .disabled(no_sinks)
            .on_click(cx.listener(|v, _, w, cx| v.open_create_rule(w, cx)))
            .render(palette, cx);

        let body = if no_sinks || self.upload_rules.is_empty() {
            v_flex()
                .w_full()
                .py(inset::EMPTY)
                .items_center()
                .gap(gap::PEER)
                .child(
                    Icon::new(IconName::Funnel)
                        .size(px(22.))
                        .text_color(palette.text_3),
                )
                .child(
                    div()
                        .text_size(sp(12.))
                        .text_color(palette.text_3)
                        .child(t.t(if no_sinks {
                            "cloudSinks.rulesNeedSink"
                        } else {
                            "cloudSinks.rulesEmpty"
                        })),
                )
        } else {
            let mut list = v_flex().w_full().gap(gap::PEER);
            for (idx, rule) in self.upload_rules.iter().enumerate() {
                list = list.child(self.render_rule_card(idx, rule, t, palette, cx));
            }
            list
        };

        section_card(
            SectionHeaderSpec {
                icon: IconName::Funnel,
                title: t.t("cloudSinks.rules"),
                subtitle: Some(t.t("cloudSinks.rulesHint")),
                highlighted: self.is_highlighted("cloudSinks.rules"),
                action: Some(add_btn),
            },
            body,
            palette,
            cx,
        )
    }

    fn render_rule_card_actions(
        &self,
        idx: usize,
        rule: &UploadRule,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let r_tog = rule.clone();
        let r_edit = rule.clone();
        let r_rm = rule.clone();
        h_flex()
            .flex_row_dir(cx)
            .items_center()
            .gap(gap::BOUND)
            .child(
                UiBtn::new(
                    SharedString::from(format!("rule-tog-{idx}")),
                    t.t(if rule.enabled {
                        "cloudSinks.disable"
                    } else {
                        "cloudSinks.enable"
                    }),
                )
                .ghost()
                .size(BtnSize::Xs)
                .on_click(cx.listener(move |v, _, w, cx| {
                    v.toggle_rule_enabled(r_tog.clone(), w, cx);
                }))
                .render(palette, cx),
            )
            .child(
                UiBtn::new(
                    SharedString::from(format!("rule-edit-{idx}")),
                    t.t("cloudSinks.edit"),
                )
                .ghost()
                .icon(IconName::Pencil)
                .size(BtnSize::Xs)
                .on_click(cx.listener(move |v, _, w, cx| {
                    v.open_edit_rule(r_edit.clone(), w, cx);
                }))
                .render(palette, cx),
            )
            .child(
                IconBtn::new(
                    SharedString::from(format!("rule-rm-{idx}")),
                    IconName::Trash,
                )
                .danger()
                .tooltip(t.t("cloudSinks.deleteRule"))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.modal = PrefModal::ConfirmRemoveRule(r_rm.clone());
                    cx.notify();
                }))
                .render(palette),
            )
    }

    fn render_rule_card(
        &self,
        idx: usize,
        rule: &UploadRule,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let sink_name = self
            .sinks
            .iter()
            .find(|s| s.id == rule.sink_id)
            .map(|s| {
                if s.label.is_empty() {
                    s.id.clone()
                } else {
                    s.label.clone()
                }
            })
            .unwrap_or_else(|| rule.sink_id.clone());
        let label = if rule.label.is_empty() {
            t.t("cloudSinks.unnamedRule")
        } else {
            rule.label.clone()
        };
        let meta = rule_meta(rule, t);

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
            .when(!rule.enabled, |el| el.opacity(0.68))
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
                                    .text_size(sp(12.5))
                                    .font_semibold()
                                    .text_color(palette.text_1)
                                    .child(label),
                            )
                            .child(pill_badge(
                                format!("→ {sink_name}"),
                                palette.text_2,
                                palette.surface_2,
                            ))
                            .when(!rule.enabled, |el| {
                                el.child(pill_badge(
                                    t.t("cloudSinks.disabled"),
                                    palette.text_3,
                                    palette.surface_2,
                                ))
                            }),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(sp(11.5))
                            .text_color(palette.text_3)
                            .child(meta),
                    ),
            )
            .child(self.render_rule_card_actions(idx, rule, t, palette, cx))
    }

    fn render_jobs_section(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let clear_btn = UiBtn::new("jobs-clear-btn", t.t("cloudSinks.clearHistory"))
            .size(BtnSize::Sm)
            .disabled(self.upload_jobs.is_empty())
            .on_click(cx.listener(|v, _, w, cx| v.clear_upload_jobs(w, cx)))
            .render(palette, cx);

        let body = if self.upload_jobs.is_empty() {
            v_flex()
                .w_full()
                .py(inset::EMPTY)
                .items_center()
                .gap(gap::PEER)
                .child(
                    Icon::new(IconName::Inbox)
                        .size(px(22.))
                        .text_color(palette.text_3),
                )
                .child(
                    div()
                        .text_size(sp(12.))
                        .text_color(palette.text_3)
                        .child(t.t("cloudSinks.noJobs")),
                )
        } else {
            let mut list = v_flex().w_full().gap(gap::PEER);
            for (idx, job) in self.upload_jobs.iter().enumerate() {
                list = list.child(self.render_job_row(idx, job, t, palette, cx));
            }
            list
        };

        section_card(
            SectionHeaderSpec {
                icon: IconName::Activity,
                title: t.t("cloudSinks.recentJobs"),
                subtitle: Some(t.t("cloudSinks.recentJobsHint")),
                highlighted: self.is_highlighted("cloudSinks.recentJobs"),
                action: Some(clear_btn),
            },
            body,
            palette,
            cx,
        )
    }

    fn render_job_row(
        &self,
        idx: usize,
        job: &UploadJobRow,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let (st_label, fg, bg) = job_status_badge(&job.status, t, palette);
        let pct: u64 = if job.status == "complete" {
            100
        } else {
            job.uploaded
                .saturating_mul(100)
                .checked_div(job.size)
                .unwrap_or(0)
                .min(100)
        };
        let size_str = if job.size == 0 {
            "—".to_string()
        } else if matches!(job.status.as_str(), "complete" | "failed" | "cancelled") {
            bytes_to_size(job.size)
        } else {
            format!(
                "{} / {}",
                bytes_to_size(job.uploaded),
                bytes_to_size(job.size)
            )
        };
        let cancellable = matches!(job.status.as_str(), "active" | "queued");
        let job_id = job.id.clone();

        h_flex()
            .flex_row_dir(cx)
            .w_full()
            .items_center()
            .gap(gap::GROUP)
            .px(inset::WELL)
            .py(inset::CONTROL)
            .rounded(px(6.))
            .bg(palette.surface_1)
            .border_1()
            .border_color(palette.border)
            .child(pill_badge(st_label, fg, bg))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(gap::BOUND)
                    .child(
                        div()
                            .truncate()
                            .text_size(sp(12.))
                            .text_color(palette.text_1)
                            .child(job.name.clone()),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(4.))
                            .rounded(px(2.))
                            .bg(palette.surface_2)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui_kit::relative(pct as f32 / 100.0))
                                    .bg(fg),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .items_end()
                    .gap(gap::BOUND)
                    .text_size(sp(11.))
                    .child(
                        div()
                            .font_medium()
                            .text_color(palette.text_1)
                            .child(format!("{pct}%")),
                    )
                    .child(div().text_color(palette.text_3).child(size_str)),
            )
            .when(cancellable, |el| {
                el.child(
                    IconBtn::new(SharedString::from(format!("job-cancel-{idx}")), IconName::X)
                        .tooltip(t.t("cloudSinks.cancelJob"))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.cancel_upload_job(job_id.clone(), w, cx);
                        }))
                        .render(palette),
                )
            })
    }

    pub(super) fn render_cloud_sink_modal(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dlg = &self.sink_dlg;
        let title = t.t(if dlg.editing_id.is_some() {
            "cloudSinks.editSink"
        } else {
            "cloudSinks.addSink"
        });

        let mut body = v_flex()
            .w_full()
            .gap(gap::GROUP)
            .child(
                fields_row(cx)
                    .child(field_column(
                        t.t("cloudSinks.label"),
                        None,
                        control_input(&self.sink_inputs.label, palette).into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        t.t("cloudSinks.protocol"),
                        None,
                        control_select(&self.sink_inputs.protocol_select).into_any_element(),
                        palette,
                    )),
            )
            .child(self.render_sink_protocol_fields(t, palette, cx))
            .child(div().h(px(1.)).bg(palette.border))
            .child(
                fields_row(cx)
                    .child(field_column(
                        t.t("cloudSinks.postAction"),
                        None,
                        control_select(&self.sink_inputs.post_action_select).into_any_element(),
                        palette,
                    ))
                    .when(dlg.post_action == PostActionChoice::Move, |el| {
                        el.child(field_column(
                            t.t("cloudSinks.moveTarget"),
                            None,
                            control_input(&self.sink_inputs.move_target, palette)
                                .into_any_element(),
                            palette,
                        ))
                    }),
            );

        if let Some(err) = &dlg.error {
            body = body.child(pref_banner(
                IconName::CircleAlert,
                err.clone(),
                palette.danger,
                palette.danger_soft,
            ));
        }

        let footer = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(
                UiBtn::new("sink-dlg-cancel", t.t("cloudSinks.cancel"))
                    .disabled(dlg.saving)
                    .on_click(cx.listener(|v, _, _, cx| {
                        if !v.sink_dlg.saving {
                            v.modal = PrefModal::None;
                            cx.notify();
                        }
                    }))
                    .render(palette, cx),
            )
            .child(
                UiBtn::new(
                    "sink-dlg-save",
                    t.t(if dlg.saving {
                        "cloudSinks.saving"
                    } else {
                        "cloudSinks.save"
                    }),
                )
                .primary()
                .loading(dlg.saving)
                .on_click(cx.listener(|v, _, w, cx| v.save_sink_dialog(w, cx)))
                .render(palette, cx),
            );

        ModalFrame::new("cloud-sink-dialog", px(540.), title, body)
            .footer(footer)
            .render(palette)
            .into_any_element()
    }

    fn render_sink_protocol_fields(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        match self.sink_dlg.protocol {
            SinkProtocol::Webdav => self.render_sink_webdav_fields(t, palette, cx),
            SinkProtocol::S3 => self.render_sink_s3_fields(t, palette, cx),
            SinkProtocol::Sftp => self.render_sink_sftp_fields(t, palette, cx),
            SinkProtocol::Ftp => self.render_sink_ftp_fields(t, palette, cx),
        }
    }

    fn render_sink_webdav_fields(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        v_flex()
            .w_full()
            .gap(gap::PEER)
            .child(field_column(
                t.t("cloudSinks.endpoint"),
                None,
                control_input(&self.sink_inputs.webdav_endpoint, palette).into_any_element(),
                palette,
            ))
            .child(field_column(
                t.t("cloudSinks.basePath"),
                Some(t.t("cloudSinks.basePathHint")),
                control_input(&self.sink_inputs.webdav_base_path, palette).into_any_element(),
                palette,
            ))
            .child(
                fields_row(cx)
                    .child(field_column(
                        t.t("cloudSinks.username"),
                        None,
                        control_input(&self.sink_inputs.webdav_user, palette).into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        t.t("cloudSinks.password"),
                        None,
                        control_input(&self.sink_inputs.webdav_pass, palette)
                            .content_type(InputContentType::Password)
                            .mask_toggle()
                            .into_any_element(),
                        palette,
                    )),
            )
            .child(self.sink_flag_checkbox(
                "sink-dav-insecure",
                "webdav-insecure",
                t.t("cloudSinks.allowInsecure"),
                Some(t.t("cloudSinks.allowInsecureHint")),
                palette,
                cx,
            ))
    }

    fn render_sink_s3_fields(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        v_flex()
            .w_full()
            .gap(gap::PEER)
            .child(field_column(
                t.t("cloudSinks.s3Endpoint"),
                None,
                control_input(&self.sink_inputs.s3_endpoint, palette).into_any_element(),
                palette,
            ))
            .child(
                fields_row(cx)
                    .child(field_column(
                        t.t("cloudSinks.s3Region"),
                        None,
                        control_input(&self.sink_inputs.s3_region, palette).into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        t.t("cloudSinks.s3Bucket"),
                        None,
                        control_input(&self.sink_inputs.s3_bucket, palette).into_any_element(),
                        palette,
                    )),
            )
            .child(
                fields_row(cx)
                    .child(field_column(
                        t.t("cloudSinks.s3AccessKey"),
                        None,
                        control_input(&self.sink_inputs.s3_access_key, palette).into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        t.t("cloudSinks.s3SecretKey"),
                        None,
                        control_input(&self.sink_inputs.s3_secret_key, palette)
                            .content_type(InputContentType::Password)
                            .mask_toggle()
                            .into_any_element(),
                        palette,
                    )),
            )
            .child(field_column(
                t.t("cloudSinks.s3Prefix"),
                Some(t.t("cloudSinks.s3PrefixHint")),
                control_input(&self.sink_inputs.s3_prefix, palette).into_any_element(),
                palette,
            ))
            .child(self.sink_flag_checkbox(
                "sink-s3-path-style",
                "s3-path-style",
                t.t("cloudSinks.s3PathStyle"),
                Some(t.t("cloudSinks.s3PathStyleHint")),
                palette,
                cx,
            ))
    }

    fn render_sink_sftp_fields(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut col = v_flex().w_full().gap(gap::PEER);
        if self.has_reusable_logins(SinkProtocol::Sftp) {
            col = col.child(field_column(
                t.t("cloudSinks.savedLogin"),
                (!self.sink_dlg.login_from.is_empty()).then(|| t.t("cloudSinks.savedLoginHint")),
                control_select(&self.sink_inputs.saved_login_select).into_any_element(),
                palette,
            ));
        }
        col.child(
            fields_row(cx)
                .child(field_column(
                    t.t("cloudSinks.host"),
                    None,
                    control_input(&self.sink_inputs.sftp_host, palette).into_any_element(),
                    palette,
                ))
                .child(div().w(px(90.)).flex_shrink_0().child(field_column(
                    t.t("cloudSinks.port"),
                    None,
                    control_input(&self.sink_inputs.sftp_port, palette).into_any_element(),
                    palette,
                ))),
        )
        .child(
            fields_row(cx)
                .child(field_column(
                    t.t("cloudSinks.username"),
                    None,
                    control_input(&self.sink_inputs.sftp_user, palette).into_any_element(),
                    palette,
                ))
                .child(field_column(
                    t.t("cloudSinks.password"),
                    None,
                    control_input(&self.sink_inputs.sftp_pass, palette)
                        .content_type(InputContentType::Password)
                        .mask_toggle()
                        .into_any_element(),
                    palette,
                )),
        )
        .child(field_column(
            t.t("cloudSinks.sftpBasePath"),
            None,
            control_input(&self.sink_inputs.sftp_base_path, palette).into_any_element(),
            palette,
        ))
        .child(field_column(
            t.t("cloudSinks.privateKey"),
            Some(t.t("cloudSinks.privateKeyHint")),
            control_textarea(&self.sink_inputs.sftp_private_key, palette).into_any_element(),
            palette,
        ))
    }

    fn render_sink_ftp_fields(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut col = v_flex().w_full().gap(gap::PEER);
        if self.has_reusable_logins(SinkProtocol::Ftp) {
            col = col.child(field_column(
                t.t("cloudSinks.savedLogin"),
                (!self.sink_dlg.login_from.is_empty()).then(|| t.t("cloudSinks.savedLoginHint")),
                control_select(&self.sink_inputs.saved_login_select).into_any_element(),
                palette,
            ));
        }
        let secure = self.sink_dlg.flags.contains("ftp-secure");
        col = col
            .child(
                fields_row(cx)
                    .child(field_column(
                        t.t("cloudSinks.host"),
                        None,
                        control_input(&self.sink_inputs.ftp_host, palette).into_any_element(),
                        palette,
                    ))
                    .child(div().w(px(90.)).flex_shrink_0().child(field_column(
                        t.t("cloudSinks.port"),
                        None,
                        control_input(&self.sink_inputs.ftp_port, palette).into_any_element(),
                        palette,
                    ))),
            )
            .child(
                fields_row(cx)
                    .child(field_column(
                        t.t("cloudSinks.username"),
                        None,
                        control_input(&self.sink_inputs.ftp_user, palette).into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        t.t("cloudSinks.password"),
                        None,
                        control_input(&self.sink_inputs.ftp_pass, palette)
                            .content_type(InputContentType::Password)
                            .mask_toggle()
                            .into_any_element(),
                        palette,
                    )),
            )
            .child(field_column(
                t.t("cloudSinks.basePath"),
                Some(t.t("cloudSinks.ftpBasePathHint")),
                control_input(&self.sink_inputs.ftp_base_path, palette).into_any_element(),
                palette,
            ))
            .child(self.sink_flag_checkbox(
                "sink-ftp-secure",
                "ftp-secure",
                t.t("cloudSinks.ftpSecure"),
                Some(t.t("cloudSinks.ftpSecureHint")),
                palette,
                cx,
            ));
        if secure {
            col = col.child(self.sink_flag_checkbox(
                "sink-ftp-insecure",
                "ftp-insecure",
                t.t("cloudSinks.allowInsecure"),
                Some(t.t("cloudSinks.allowInsecureHint")),
                palette,
                cx,
            ));
        }
        col
    }

    fn sink_flag_checkbox(
        &self,
        id: &'static str,
        flag: &'static str,
        label: String,
        hint: Option<String>,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        v_flex()
            .w_full()
            .gap(gap::BOUND)
            .child(
                Checkbox::new(id)
                    .checked(self.sink_dlg.flags.contains(flag))
                    .label(label)
                    .on_click(cx.listener(move |v, val: &bool, _, cx| {
                        if *val {
                            v.sink_dlg.flags.insert(flag);
                        } else {
                            v.sink_dlg.flags.remove(flag);
                        }
                        cx.notify();
                    })),
            )
            .when_some(hint, |el, h| {
                el.child(div().text_size(sp(11.)).text_color(palette.text_3).child(h))
            })
    }

    fn render_rule_ext_and_size_row(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        fields_row(cx)
            .child(field_column(
                t.t("cloudSinks.ruleExtensions"),
                None,
                control_input(&self.rule_inputs.extensions, palette).into_any_element(),
                palette,
            ))
            .child(field_column(
                format!("{} (MB)", t.t("cloudSinks.ruleSize")),
                None,
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .gap(gap::PEER)
                    .child(control_input(&self.rule_inputs.min_size_mb, palette).flex_1())
                    .child(
                        div()
                            .text_size(sp(12.))
                            .text_color(palette.text_3)
                            .child("→"),
                    )
                    .child(control_input(&self.rule_inputs.max_size_mb, palette).flex_1())
                    .into_any_element(),
                palette,
            ))
    }

    pub(super) fn render_cloud_rule_modal(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dlg = &self.rule_dlg;
        let title = t.t(if dlg.editing_id.is_some() {
            "cloudSinks.editRule"
        } else {
            "cloudSinks.addRule"
        });
        let (cats_row, kinds_row) = self.render_rule_chip_pickers(t, palette, cx);

        let mut body = v_flex()
            .w_full()
            .gap(gap::GROUP)
            .child(
                fields_row(cx)
                    .child(field_column(
                        t.t("cloudSinks.label"),
                        None,
                        control_input(&self.rule_inputs.label, palette).into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        t.t("cloudSinks.ruleTarget"),
                        None,
                        control_select(&self.rule_inputs.sink_select).into_any_element(),
                        palette,
                    )),
            )
            .child(field_column(
                t.t("cloudSinks.ruleCategories"),
                None,
                cats_row.into_any_element(),
                palette,
            ))
            .child(field_column(
                t.t("cloudSinks.ruleTaskKinds"),
                None,
                kinds_row.into_any_element(),
                palette,
            ))
            .child(self.render_rule_ext_and_size_row(t, palette, cx))
            .child(
                div()
                    .text_size(sp(11.))
                    .text_color(palette.text_3)
                    .child(t.t("cloudSinks.ruleConditionsHint")),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap(gap::BOUND)
                    .child(
                        Checkbox::new("rule-dlg-enabled")
                            .checked(dlg.enabled)
                            .label(t.t("cloudSinks.ruleEnabled"))
                            .on_click(cx.listener(|v, val: &bool, _, cx| {
                                v.rule_dlg.enabled = *val;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_size(sp(11.))
                            .text_color(palette.text_3)
                            .child(t.t("cloudSinks.ruleEnabledHint")),
                    ),
            );

        if let Some(err) = &dlg.error {
            body = body.child(pref_banner(
                IconName::CircleAlert,
                err.clone(),
                palette.danger,
                palette.danger_soft,
            ));
        }

        let footer = self.render_rule_modal_footer(t, palette, cx);
        ModalFrame::new("cloud-rule-dialog", px(540.), title, body)
            .footer(footer)
            .render(palette)
            .into_any_element()
    }

    fn render_rule_modal_footer(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let saving = self.rule_dlg.saving;
        h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(
                UiBtn::new("rule-dlg-cancel", t.t("cloudSinks.cancel"))
                    .disabled(saving)
                    .on_click(cx.listener(|v, _, _, cx| {
                        if !v.rule_dlg.saving {
                            v.modal = PrefModal::None;
                            cx.notify();
                        }
                    }))
                    .render(palette, cx),
            )
            .child(
                UiBtn::new("rule-dlg-save", t.t("cloudSinks.save"))
                    .primary()
                    .loading(saving)
                    .on_click(cx.listener(|v, _, w, cx| v.save_rule_dialog(w, cx)))
                    .render(palette, cx),
            )
    }

    pub(super) fn has_reusable_logins(&self, protocol: SinkProtocol) -> bool {
        if self.sink_dlg.editing_id.is_some() {
            return false;
        }
        let filtered: Vec<UploadSinkRecord> = self
            .sinks
            .iter()
            .filter(|s| SinkProtocol::from_config(&s.config) == protocol)
            .cloned()
            .collect();
        !saved_logins(&filtered).is_empty()
    }

    pub(super) fn sync_saved_login_choices(&self, window: &mut Window, cx: &mut Context<Self>) {
        let t = self.core.i18n();
        let filtered: Vec<UploadSinkRecord> = self
            .sinks
            .iter()
            .filter(|s| SinkProtocol::from_config(&s.config) == self.sink_dlg.protocol)
            .cloned()
            .collect();
        let mut choices = vec![Choice(t.t("cloudSinks.savedLoginNone"), "none".to_string())];
        for l in saved_logins(&filtered) {
            choices.push(Choice(format!("{} · {}", l.label, l.account), l.id));
        }
        let selected = if self.sink_dlg.login_from.is_empty() {
            "none"
        } else {
            &self.sink_dlg.login_from
        };
        set_select_items_and_value(
            &self.sink_inputs.saved_login_select,
            choices,
            selected,
            window,
            cx,
        );
    }

    pub(super) fn apply_reusable_login(
        &mut self,
        sink_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if sink_id == "none" {
            self.sink_dlg.login_from.clear();
            cx.notify();
            return;
        }
        let Some(sink) = self.sinks.iter().find(|s| s.id == sink_id).cloned() else {
            return;
        };
        self.sink_dlg.login_from = sink.id;
        match sink.config {
            SinkConfig::Sftp(c) => {
                set_input_value(&self.sink_inputs.sftp_host, &c.host, window, cx);
                set_input_value(
                    &self.sink_inputs.sftp_port,
                    &c.port.max(1).to_string(),
                    window,
                    cx,
                );
                set_input_value(&self.sink_inputs.sftp_user, &c.username, window, cx);
                set_input_value(&self.sink_inputs.sftp_pass, "", window, cx);
                set_textarea_value(&self.sink_inputs.sftp_private_key, "", window, cx);
            }
            SinkConfig::Ftp(c) => {
                set_input_value(&self.sink_inputs.ftp_host, &c.host, window, cx);
                set_input_value(
                    &self.sink_inputs.ftp_port,
                    &c.port.max(1).to_string(),
                    window,
                    cx,
                );
                set_input_value(&self.sink_inputs.ftp_user, &c.username, window, cx);
                set_input_value(&self.sink_inputs.ftp_pass, "", window, cx);
                if c.secure {
                    self.sink_dlg.flags.insert("ftp-secure");
                } else {
                    self.sink_dlg.flags.remove("ftp-secure");
                }
                if c.insecure {
                    self.sink_dlg.flags.insert("ftp-insecure");
                } else {
                    self.sink_dlg.flags.remove("ftp-insecure");
                }
            }
            SinkConfig::Webdav(_) | SinkConfig::S3(_) => {}
        }
        cx.notify();
    }

    fn open_create_sink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let t = self.core.i18n();
        self.sink_dlg = SinkDialogState::default();
        self.clear_sink_inputs(window, cx);
        set_select_items_and_value(
            &self.sink_inputs.protocol_select,
            sink_protocol_choices(),
            "webdav",
            window,
            cx,
        );
        set_select_items_and_value(
            &self.sink_inputs.post_action_select,
            post_action_choices(&t),
            "keep",
            window,
            cx,
        );
        self.sync_saved_login_choices(window, cx);
        self.modal = PrefModal::CloudSink;
        cx.notify();
    }

    fn open_edit_sink(
        &mut self,
        sink: UploadSinkRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let t = self.core.i18n();
        let proto = SinkProtocol::from_config(&sink.config);
        let post = PostActionChoice::from_engine(sink.post_action);
        self.sink_dlg = SinkDialogState {
            editing_id: Some(sink.id.clone()),
            protocol: proto,
            login_from: String::new(),
            post_action: post,
            flags: Default::default(),
            saving: false,
            error: None,
        };
        self.clear_sink_inputs(window, cx);
        set_input_value(&self.sink_inputs.label, &sink.label, window, cx);
        let move_s = sink
            .move_target
            .as_deref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        set_input_value(&self.sink_inputs.move_target, &move_s, window, cx);
        match sink.config {
            SinkConfig::Webdav(c) => {
                set_input_value(&self.sink_inputs.webdav_endpoint, &c.endpoint, window, cx);
                set_input_value(&self.sink_inputs.webdav_base_path, &c.base_path, window, cx);
                set_input_value(&self.sink_inputs.webdav_user, &c.username, window, cx);
                if c.insecure {
                    self.sink_dlg.flags.insert("webdav-insecure");
                }
            }
            SinkConfig::S3(c) => {
                set_input_value(&self.sink_inputs.s3_endpoint, &c.endpoint, window, cx);
                set_input_value(&self.sink_inputs.s3_region, &c.region, window, cx);
                set_input_value(&self.sink_inputs.s3_bucket, &c.bucket, window, cx);
                set_input_value(
                    &self.sink_inputs.s3_access_key,
                    &c.access_key_id,
                    window,
                    cx,
                );
                set_input_value(&self.sink_inputs.s3_prefix, &c.prefix, window, cx);
                if c.force_path_style {
                    self.sink_dlg.flags.insert("s3-path-style");
                }
            }
            SinkConfig::Sftp(c) => {
                set_input_value(&self.sink_inputs.sftp_host, &c.host, window, cx);
                set_input_value(
                    &self.sink_inputs.sftp_port,
                    &c.port.max(1).to_string(),
                    window,
                    cx,
                );
                set_input_value(&self.sink_inputs.sftp_user, &c.username, window, cx);
                set_input_value(&self.sink_inputs.sftp_base_path, &c.base_path, window, cx);
            }
            SinkConfig::Ftp(c) => {
                set_input_value(&self.sink_inputs.ftp_host, &c.host, window, cx);
                set_input_value(
                    &self.sink_inputs.ftp_port,
                    &c.port.max(1).to_string(),
                    window,
                    cx,
                );
                set_input_value(&self.sink_inputs.ftp_user, &c.username, window, cx);
                set_input_value(&self.sink_inputs.ftp_base_path, &c.base_path, window, cx);
                if c.secure {
                    self.sink_dlg.flags.insert("ftp-secure");
                }
                if c.insecure {
                    self.sink_dlg.flags.insert("ftp-insecure");
                }
            }
        }
        set_select_items_and_value(
            &self.sink_inputs.protocol_select,
            sink_protocol_choices(),
            proto.as_str(),
            window,
            cx,
        );
        set_select_items_and_value(
            &self.sink_inputs.post_action_select,
            post_action_choices(&t),
            post.as_str(),
            window,
            cx,
        );
        self.modal = PrefModal::CloudSink;
        cx.notify();
    }

    fn clear_sink_inputs(&self, window: &mut Window, cx: &mut Context<Self>) {
        let i = &self.sink_inputs;
        for inp in [
            &i.label,
            &i.webdav_endpoint,
            &i.webdav_base_path,
            &i.webdav_user,
            &i.webdav_pass,
            &i.s3_endpoint,
            &i.s3_bucket,
            &i.s3_access_key,
            &i.s3_secret_key,
            &i.s3_prefix,
            &i.sftp_host,
            &i.sftp_user,
            &i.sftp_pass,
            &i.sftp_base_path,
            &i.ftp_host,
            &i.ftp_user,
            &i.ftp_pass,
            &i.ftp_base_path,
            &i.move_target,
        ] {
            set_input_value(inp, "", window, cx);
        }
        set_input_value(&i.s3_region, "us-east-1", window, cx);
        set_input_value(&i.sftp_port, "22", window, cx);
        set_input_value(&i.ftp_port, "21", window, cx);
        set_textarea_value(&i.sftp_private_key, "", window, cx);
    }

    fn build_sink_config(&self, t: &I18n, cx: &Context<Self>) -> Result<SinkConfig, String> {
        let i = &self.sink_inputs;
        match self.sink_dlg.protocol {
            SinkProtocol::Webdav => Ok(SinkConfig::Webdav(WebdavConfig {
                endpoint: i.webdav_endpoint.read(cx).value().trim().to_string(),
                base_path: i.webdav_base_path.read(cx).value().trim().to_string(),
                username: i.webdav_user.read(cx).value().to_string(),
                password: i.webdav_pass.read(cx).value().to_string(),
                insecure: self.sink_dlg.flags.contains("webdav-insecure"),
            })),
            SinkProtocol::S3 => Ok(SinkConfig::S3(S3Config {
                endpoint: i.s3_endpoint.read(cx).value().trim().to_string(),
                region: i.s3_region.read(cx).value().trim().to_string(),
                bucket: i.s3_bucket.read(cx).value().trim().to_string(),
                access_key_id: i.s3_access_key.read(cx).value().trim().to_string(),
                secret_access_key: i.s3_secret_key.read(cx).value().trim().to_string(),
                prefix: i.s3_prefix.read(cx).value().trim().to_string(),
                force_path_style: self.sink_dlg.flags.contains("s3-path-style"),
            })),
            SinkProtocol::Sftp => {
                let raw = i.sftp_port.read(cx).value();
                let port = parse_sink_port(raw.trim(), 22, t)?;
                Ok(SinkConfig::Sftp(SftpConfig {
                    host: i.sftp_host.read(cx).value().trim().to_string(),
                    port,
                    username: i.sftp_user.read(cx).value().trim().to_string(),
                    password: i.sftp_pass.read(cx).value().to_string(),
                    private_key: i.sftp_private_key.read(cx).value().to_string(),
                    base_path: i.sftp_base_path.read(cx).value().trim().to_string(),
                }))
            }
            SinkProtocol::Ftp => {
                let raw = i.ftp_port.read(cx).value();
                let port = parse_sink_port(raw.trim(), 21, t)?;
                Ok(SinkConfig::Ftp(FtpConfig {
                    host: i.ftp_host.read(cx).value().trim().to_string(),
                    port,
                    username: i.ftp_user.read(cx).value().to_string(),
                    password: i.ftp_pass.read(cx).value().to_string(),
                    base_path: i.ftp_base_path.read(cx).value().trim().to_string(),
                    secure: self.sink_dlg.flags.contains("ftp-secure"),
                    insecure: self.sink_dlg.flags.contains("ftp-insecure"),
                }))
            }
        }
    }

    fn save_sink_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let t = self.core.i18n();
        let label = self.sink_inputs.label.read(cx).value().trim().to_string();
        let config = match self.build_sink_config(&t, cx) {
            Ok(cfg) => cfg,
            Err(msg) => {
                self.sink_dlg.error = Some(msg);
                cx.notify();
                return;
            }
        };
        let move_target = self
            .sink_inputs
            .move_target
            .read(cx)
            .value()
            .trim()
            .to_string();
        let editing_id = self.sink_dlg.editing_id.clone();

        let valid_login_from = if editing_id.is_none() && !self.sink_dlg.login_from.is_empty() {
            self.sinks
                .iter()
                .find(|s| s.id == self.sink_dlg.login_from && same_login_server(&s.config, &config))
                .map(|s| s.id.clone())
        } else {
            None
        };

        let err = validate_sink_config(
            &SinkValidationCtx {
                label: &label,
                config: &config,
                editing_id: editing_id.as_deref(),
                has_saved_login: valid_login_from.is_some(),
                existing_sinks: &self.sinks,
                post_action: self.sink_dlg.post_action,
                move_target: &move_target,
            },
            &t,
        );
        if let Some(msg) = err {
            self.sink_dlg.error = Some(msg);
            cx.notify();
            return;
        }

        let existing = editing_id
            .as_deref()
            .and_then(|id| self.sinks.iter().find(|s| s.id == id));
        let record = UploadSinkRecord {
            id: editing_id.clone().unwrap_or_default(),
            label,
            config,
            post_action: self.sink_dlg.post_action.to_engine(),
            move_target: if move_target.is_empty() {
                None
            } else {
                Some(PathBuf::from(move_target))
            },
            created_at: existing.map_or_else(now_millis, |s| s.created_at),
            last_used_at: existing.and_then(|s| s.last_used_at),
        };
        self.sink_dlg.saving = true;
        self.sink_dlg.error = None;
        cx.notify();

        spawn_core_result(
            &self.core,
            move |c| async move {
                if editing_id.is_some() {
                    c.update_upload_sink(record).await
                } else {
                    c.add_upload_sink(record, valid_login_from)
                        .await
                        .map(|_| ())
                }
            },
            window,
            cx,
            |v, res, w, cx| {
                v.sink_dlg.saving = false;
                match res {
                    Ok(()) => {
                        v.modal = PrefModal::None;
                        v.refresh_cloud_sinks_data(w, cx);
                    }
                    Err(e) => v.sink_dlg.error = Some(e),
                }
                cx.notify();
            },
        );
    }

    fn test_sink(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.testing_sink_id = Some(id.clone());
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move { c.test_upload_sink(&id).await },
            window,
            cx,
            |v, res, w, cx| {
                v.testing_sink_id = None;
                let t = v.core.i18n();
                match res {
                    Ok(()) => toast::success(t.t("cloudSinks.testOk"), w, cx),
                    Err(e) => toast::error(format!("{}: {e}", t.t("cloudSinks.testFail")), w, cx),
                }
                cx.notify();
            },
        );
    }

    fn set_default_sink(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        spawn_core_result(
            &self.core,
            move |c| async move { c.set_default_upload_sink(Some(id)).await },
            window,
            cx,
            |v, res, w, cx| {
                if let Err(e) = res {
                    toast::error(e, w, cx);
                }
                v.refresh_cloud_sinks_data(w, cx);
            },
        );
    }

    pub(super) fn execute_remove_sink(
        &mut self,
        sink: UploadSinkRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label = if sink.label.is_empty() {
            sink.id.clone()
        } else {
            sink.label.clone()
        };
        let id = sink.id;
        spawn_core_result(
            &self.core,
            move |c| async move { c.remove_upload_sink(&id).await },
            window,
            cx,
            move |v, res, w, cx| match res {
                Ok(()) => {
                    toast::success(
                        v.core
                            .i18n()
                            .t_args("cloudSinks.removed", &[("label", &label)]),
                        w,
                        cx,
                    );
                    v.refresh_cloud_sinks_data(w, cx);
                }
                Err(e) => toast::error(e, w, cx),
            },
        );
    }

    fn open_create_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let default_sink = self
            .default_sink_id
            .clone()
            .or_else(|| self.sinks.first().map(|s| s.id.clone()))
            .unwrap_or_default();
        self.rule_dlg = RuleDialogState {
            editing_id: None,
            sink_id: default_sink.clone(),
            categories: Default::default(),
            task_kinds: Default::default(),
            enabled: true,
            saving: false,
            error: None,
        };
        set_input_value(&self.rule_inputs.label, "", window, cx);
        set_input_value(&self.rule_inputs.extensions, "", window, cx);
        set_input_value(&self.rule_inputs.min_size_mb, "", window, cx);
        set_input_value(&self.rule_inputs.max_size_mb, "", window, cx);
        self.sync_rule_sink_choices(&default_sink, window, cx);
        self.modal = PrefModal::CloudRule;
        cx.notify();
    }

    fn open_edit_rule(&mut self, rule: UploadRule, window: &mut Window, cx: &mut Context<Self>) {
        self.rule_dlg = RuleDialogState {
            editing_id: Some(rule.id),
            sink_id: rule.sink_id.clone(),
            categories: rule.r#match.categories.into_iter().collect(),
            task_kinds: rule.r#match.task_kinds.into_iter().collect(),
            enabled: rule.enabled,
            saving: false,
            error: None,
        };
        set_input_value(&self.rule_inputs.label, &rule.label, window, cx);
        set_input_value(
            &self.rule_inputs.extensions,
            &rule.r#match.extensions.join(", "),
            window,
            cx,
        );
        let min_s = rule
            .r#match
            .min_size
            .filter(|&v| v > 0)
            .map(|v| ((v as f64) / (MIB as f64)).round().max(1.0) as u64)
            .map(|v| v.to_string())
            .unwrap_or_default();
        let max_s = rule
            .r#match
            .max_size
            .filter(|&v| v > 0)
            .map(|v| ((v as f64) / (MIB as f64)).round().max(1.0) as u64)
            .map(|v| v.to_string())
            .unwrap_or_default();
        set_input_value(&self.rule_inputs.min_size_mb, &min_s, window, cx);
        set_input_value(&self.rule_inputs.max_size_mb, &max_s, window, cx);
        self.sync_rule_sink_choices(&rule.sink_id, window, cx);
        self.modal = PrefModal::CloudRule;
        cx.notify();
    }

    fn sync_rule_sink_choices(&self, selected: &str, window: &mut Window, cx: &mut Context<Self>) {
        let choices: Vec<Choice<String>> = self
            .sinks
            .iter()
            .map(|s| {
                let lbl = if s.label.is_empty() {
                    s.id.clone()
                } else {
                    s.label.clone()
                };
                Choice(lbl, s.id.clone())
            })
            .collect();
        set_select_items_and_value(&self.rule_inputs.sink_select, choices, selected, window, cx);
    }

    fn save_rule_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let t = self.core.i18n();
        let label = self.rule_inputs.label.read(cx).value().trim().to_string();
        let min_mb = self
            .rule_inputs
            .min_size_mb
            .read(cx)
            .value()
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|&v| v.is_finite() && v > 0.0);
        let max_mb = self
            .rule_inputs
            .max_size_mb
            .read(cx)
            .value()
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|&v| v.is_finite() && v > 0.0);

        if label.is_empty() {
            self.rule_dlg.error = Some(t.t("cloudSinks.errLabelRequired"));
            cx.notify();
            return;
        }
        if self.rule_dlg.sink_id.is_empty() {
            self.rule_dlg.error = Some(t.t("cloudSinks.errRuleSinkRequired"));
            cx.notify();
            return;
        }
        if let (Some(mn), Some(mx)) = (min_mb, max_mb) {
            if mn > mx {
                self.rule_dlg.error = Some(t.t("cloudSinks.errRuleSizeRange"));
                cx.notify();
                return;
            }
        }

        let editing_id = self.rule_dlg.editing_id.clone();
        let rule = UploadRule {
            id: editing_id.clone().unwrap_or_default(),
            label,
            sink_id: self.rule_dlg.sink_id.clone(),
            enabled: self.rule_dlg.enabled,
            r#match: RuleMatch {
                categories: self.rule_dlg.categories.iter().cloned().collect(),
                extensions: parse_extensions(&self.rule_inputs.extensions.read(cx).value()),
                task_kinds: self.rule_dlg.task_kinds.iter().cloned().collect(),
                min_size: min_mb.map(|v| (v * MIB as f64).round() as u64),
                max_size: max_mb.map(|v| (v * MIB as f64).round() as u64),
            },
        };
        self.rule_dlg.saving = true;
        self.rule_dlg.error = None;
        cx.notify();

        spawn_core_result(
            &self.core,
            move |c| async move {
                if editing_id.is_some() {
                    c.update_upload_rule(rule).await
                } else {
                    c.add_upload_rule(rule).await.map(|_| ())
                }
            },
            window,
            cx,
            |v, res, w, cx| {
                v.rule_dlg.saving = false;
                match res {
                    Ok(()) => {
                        v.modal = PrefModal::None;
                        v.refresh_cloud_sinks_data(w, cx);
                    }
                    Err(e) => v.rule_dlg.error = Some(e),
                }
                cx.notify();
            },
        );
    }

    fn toggle_rule_enabled(
        &mut self,
        mut rule: UploadRule,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        rule.enabled = !rule.enabled;
        spawn_core_result(
            &self.core,
            move |c| async move { c.update_upload_rule(rule).await },
            window,
            cx,
            |v, res, w, cx| {
                if let Err(e) = res {
                    toast::error(e, w, cx);
                }
                v.refresh_cloud_sinks_data(w, cx);
            },
        );
    }

    pub(super) fn execute_remove_rule(
        &mut self,
        rule: UploadRule,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        spawn_core_result(
            &self.core,
            move |c| async move { c.remove_upload_rule(&rule.id).await },
            window,
            cx,
            |v, res, w, cx| {
                if let Err(e) = res {
                    toast::error(e, w, cx);
                }
                v.refresh_cloud_sinks_data(w, cx);
            },
        );
    }

    fn cancel_upload_job(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        spawn_core_result(
            &self.core,
            move |c| async move { c.cancel_upload_job(&id).await },
            window,
            cx,
            |v, res, w, cx| {
                if let Err(e) = res {
                    toast::error(e, w, cx);
                }
                v.refresh_cloud_sinks_data(w, cx);
            },
        );
    }

    fn clear_upload_jobs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        spawn_core(
            &self.core,
            |c| async move {
                c.clear_upload_history().await;
            },
            window,
            cx,
            |v, _, w, cx| v.refresh_cloud_sinks_data(w, cx),
        );
    }
}

struct SinkCardActions {
    id_test: String,
    id_def: String,
    sink_edit: UploadSinkRecord,
    sink_rm: UploadSinkRecord,
    is_default: bool,
    testing: bool,
}

struct SinkValidationCtx<'a> {
    label: &'a str,
    config: &'a SinkConfig,
    editing_id: Option<&'a str>,
    has_saved_login: bool,
    existing_sinks: &'a [UploadSinkRecord],
    post_action: PostActionChoice,
    move_target: &'a str,
}

fn validate_sink_config(ctx: &SinkValidationCtx<'_>, t: &I18n) -> Option<String> {
    if ctx.label.is_empty() {
        return Some(t.t("cloudSinks.errLabelRequired"));
    }
    match ctx.config {
        SinkConfig::Webdav(c) => {
            if c.endpoint.is_empty() {
                return Some(t.t("cloudSinks.errEndpointRequired"));
            }
        }
        SinkConfig::S3(c) => {
            if c.endpoint.is_empty() {
                return Some(t.t("cloudSinks.errS3EndpointRequired"));
            }
            if c.bucket.is_empty() {
                return Some(t.t("cloudSinks.errS3BucketRequired"));
            }
            if c.access_key_id.is_empty() {
                return Some(t.t("cloudSinks.errS3AccessKeyRequired"));
            }
            if ctx.editing_id.is_none() && c.secret_access_key.is_empty() {
                return Some(t.t("cloudSinks.errS3SecretKeyRequired"));
            }
        }
        SinkConfig::Sftp(c) => {
            if c.host.is_empty() {
                return Some(t.t("cloudSinks.errSftpHostRequired"));
            }
            if c.username.is_empty() {
                return Some(t.t("cloudSinks.errSftpUsernameRequired"));
            }
            if ctx.editing_id.is_none()
                && !ctx.has_saved_login
                && c.password.is_empty()
                && c.private_key.is_empty()
            {
                return Some(t.t("cloudSinks.errSftpAuthRequired"));
            }
        }
        SinkConfig::Ftp(c) => {
            if c.host.is_empty() {
                return Some(t.t("cloudSinks.errFtpHostRequired"));
            }
        }
    }
    if let Some(id) = ctx.editing_id {
        if let Some(prev) = ctx.existing_sinks.iter().find(|s| s.id == id) {
            if !same_sink_server(&prev.config, ctx.config) && secret_missing(ctx.config) {
                return Some(t.t("cloudSinks.errSecretForNewServer"));
            }
        }
    }
    if ctx.post_action == PostActionChoice::Move && ctx.move_target.is_empty() {
        return Some(t.t("cloudSinks.errMoveTargetRequired"));
    }
    None
}

fn job_status_badge(
    status: &str,
    t: &I18n,
    palette: RisukoPalette,
) -> (String, gpui_kit::Hsla, gpui_kit::Hsla) {
    match status {
        "active" => (
            t.t("cloudSinks.jobStatusActive"),
            palette.primary,
            palette.primary_soft,
        ),
        "complete" => (
            t.t("cloudSinks.jobStatusComplete"),
            palette.success,
            palette.success_soft,
        ),
        "failed" => (
            t.t("cloudSinks.jobStatusFailed"),
            palette.danger,
            palette.danger_soft,
        ),
        "cancelled" => (
            t.t("cloudSinks.jobStatusCancelled"),
            palette.text_3,
            palette.surface_2,
        ),
        _ => (
            t.t("cloudSinks.jobStatusQueued"),
            palette.warning,
            palette.warning_soft,
        ),
    }
}

fn parse_sink_port(raw: &str, default: u16, t: &I18n) -> Result<u16, String> {
    if raw.is_empty() {
        return Ok(default);
    }
    match raw.parse::<u16>() {
        Ok(p) if p >= 1 => Ok(p),
        _ => Err(t.t("preferences.usenet-validation-port")),
    }
}
