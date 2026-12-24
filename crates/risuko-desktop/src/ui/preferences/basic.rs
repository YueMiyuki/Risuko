use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, Context, Div, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::preferences::new_uuid_v4;
use serde_json::json;

use crate::ui::dialogs::history_dir::render_history_dir_popover;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{mono_font_family, sp, RisukoPalette};
use crate::ui::widgets::{card_box, narrow_control, BtnSize, IconBtn, UiBtn};
use crate::ui::{control_input, control_select, control_textarea, prompt_directory};

use super::helpers::{
    cfg_str, field_column, field_column_icon, fields_row, section_card, toggle_row,
    SectionHeaderSpec, FILE_CATEGORIES,
};
use super::state::{make_input, set_input_value, RoutingRuleDraft};
use super::PreferencesView;

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

impl PreferencesView {
    pub(super) fn render_basic_tab(
        &self,
        narrow: bool,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        vec![
            self.render_basic_startup_section(t, palette, cx),
            self.render_basic_default_dir_section(t, palette, cx),
            self.render_basic_category_dirs_section(t, palette, cx),
            self.render_basic_routing_rules_section(t, palette, cx),
            self.render_basic_transfer_section(narrow, t, palette, cx),
            self.render_basic_bt_section(t, palette, cx),
            self.render_basic_task_manage_section(t, palette, cx),
            self.render_version_footer_card(palette, cx),
        ]
    }

    fn render_basic_startup_section(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let selects = fields_row(cx).child(field_column(
            t.t("preferences.language"),
            None,
            div()
                .id("pref-select-language")
                .w_full()
                .test_support()
                .child(control_select(&self.basic_selects.language))
                .into_any_element(),
            palette,
        ));
        #[cfg(target_os = "macos")]
        let selects = selects.child(field_column(
            t.t("preferences.run-mode"),
            None,
            control_select(&self.basic_selects.run_mode).into_any_element(),
            palette,
        ));

        let body = v_flex()
            .w_full()
            .gap(gap::PEER)
            .child(selects)
            .child(self.draft_checkbox_row(
                "cb-open-at-login",
                "open-at-login",
                t.t("preferences.open-at-login"),
                None,
                palette,
                cx,
            ))
            .child(self.draft_checkbox_row(
                "cb-resume-all",
                "resume-all-when-app-launched",
                t.t("preferences.auto-resume-all"),
                None,
                palette,
                cx,
            ))
            .child(self.draft_checkbox_row(
                "cb-purge-record",
                "purge-record-on-start",
                t.t("preferences.purge-record-on-start"),
                None,
                palette,
                cx,
            ));

        section_card(
            SectionHeaderSpec {
                icon: IconName::Globe,
                title: t.t_args(
                    "preferences.two-topics",
                    &[
                        ("first", &t.t("preferences.language")),
                        ("second", &t.t("preferences.startup")),
                    ],
                ),
                subtitle: None,
                highlighted: self.is_highlighted("preferences.language")
                    || self.is_highlighted("preferences.run-mode")
                    || self.is_highlighted("preferences.open-at-login")
                    || self.is_highlighted("preferences.auto-resume-all")
                    || self.is_highlighted("preferences.purge-record-on-start"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_basic_default_dir_section(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let weak = cx.entity().downgrade();
        let weak_change = weak.clone();
        let on_select = Rc::new(move |dir: String, w: &mut Window, cx: &mut gpui_kit::App| {
            let _ = weak.update(cx, |v, cx| {
                set_input_value(&v.basic_inputs.dir, &dir, w, cx);
                cx.notify();
            });
        });
        let on_change = Rc::new(move |w: &mut Window, cx: &mut gpui_kit::App| {
            let _ = weak_change.update(cx, |v, cx| {
                v.reload_config_snapshot(w, cx);
            });
        });
        let history_btn = render_history_dir_popover(
            "pref-dir-history",
            self.core.clone(),
            palette,
            on_select,
            on_change,
        );
        let pick_btn = UiBtn::new("pref-pick-dir", t.t("app.browse"))
            .icon(IconName::FolderOpen)
            .size(BtnSize::Sm)
            .height_px(34.)
            .test_support()
            .on_click(cx.listener(|v, _, w, cx| v.pick_default_directory(w, cx)))
            .render(palette, cx);

        let row = h_flex()
            .flex_row_dir(cx)
            .w_full()
            .items_center()
            .gap(gap::PEER)
            .child(history_btn)
            .child(
                control_input(&self.basic_inputs.dir, palette, cx)
                    .readonly(true)
                    .flex_1(),
            )
            .child(pick_btn);

        section_card(
            SectionHeaderSpec {
                icon: IconName::FolderDown,
                title: t.t("preferences.default-dir"),
                subtitle: None,
                highlighted: self.is_highlighted("preferences.default-dir"),
                action: None,
            },
            row,
            palette,
            cx,
        )
    }

    fn render_basic_category_dirs_section(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut grid = v_flex().w_full().gap(gap::PEER);
        for cat in FILE_CATEGORIES {
            let cur = self
                .draft
                .category_dirs
                .get(cat)
                .cloned()
                .unwrap_or_default();
            let has_path = !cur.is_empty();
            let display = if has_path { cur } else { "—".to_string() };
            let cat_pick = cat.to_string();
            let cat_clear = cat.to_string();
            let row = h_flex()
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
                        .w(px(110.))
                        .flex_shrink_0()
                        .text_size(sp(12.))
                        .font_medium()
                        .text_color(palette.text_1)
                        .child(t.t(&format!("preferences.file-category-{cat}"))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(sp(11.5))
                        .text_color(if has_path {
                            palette.text_1
                        } else {
                            palette.text_3
                        })
                        .child(display),
                )
                .child(
                    IconBtn::new(
                        SharedString::from(format!("cat-pick-{cat}")),
                        IconName::FolderOpen,
                    )
                    .tooltip(t.t("app.browse"))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.pick_category_directory(cat_pick.clone(), w, cx);
                    }))
                    .render(palette),
                )
                .when(has_path, |el| {
                    el.child(
                        IconBtn::new(SharedString::from(format!("cat-clear-{cat}")), IconName::X)
                            .danger()
                            .tooltip(t.t("app.reset"))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.draft.category_dirs.remove(&cat_clear);
                                cx.notify();
                            }))
                            .render(palette),
                    )
                });
            grid = grid.child(row);
        }

        section_card(
            SectionHeaderSpec {
                icon: IconName::FolderTree,
                title: t.t("preferences.file-category-dirs"),
                subtitle: Some(t.t("preferences.file-category-dirs-tips")),
                highlighted: self.is_highlighted("preferences.file-category-dirs"),
                action: None,
            },
            grid,
            palette,
            cx,
        )
    }

    fn render_basic_routing_rules_section(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let add_btn = UiBtn::new("add-routing-rule", t.t("preferences.task-routing-rule-add"))
            .icon(IconName::Plus)
            .size(BtnSize::Xs)
            .on_click(cx.listener(|v, _, w, cx| {
                let tr = v.core.i18n();
                let rule = RoutingRuleDraft {
                    id: new_uuid_v4(),
                    pattern: make_input(
                        tr.t("preferences.task-routing-rule-pattern-placeholder"),
                        w,
                        cx,
                    ),
                    label: make_input(
                        tr.t("preferences.task-routing-rule-label-placeholder"),
                        w,
                        cx,
                    ),
                    dir: make_input(tr.t("preferences.task-routing-rule-dir-placeholder"), w, cx),
                    enabled: true,
                };
                v.draft.routing_rules.push(rule);
                cx.notify();
            }))
            .render(palette, cx);

        let mut list = v_flex().w_full().gap(gap::PEER);
        if !self.draft.routing_rules.is_empty() {
            for (idx, rule) in self.draft.routing_rules.iter().enumerate() {
                let id_tog = rule.id.clone();
                let id_pick = rule.id.clone();
                let id_rm = rule.id.clone();
                let row = h_flex()
                    .flex_row_dir(cx)
                    .w_full()
                    .items_center()
                    .gap(gap::PEER)
                    .child(
                        Checkbox::new(SharedString::from(format!("rr-en-{idx}")))
                            .checked(rule.enabled)
                            .on_click(cx.listener(move |v, val: &bool, _, cx| {
                                if let Some(r) =
                                    v.draft.routing_rules.iter_mut().find(|r| r.id == id_tog)
                                {
                                    r.enabled = *val;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(control_input(&rule.pattern, palette, cx).w(px(140.)))
                    .child(control_input(&rule.label, palette, cx).w(px(110.)))
                    .child(control_input(&rule.dir, palette, cx).flex_1())
                    .child(
                        IconBtn::new(
                            SharedString::from(format!("rr-pick-{idx}")),
                            IconName::FolderOpen,
                        )
                        .input_addon()
                        .tooltip(t.t("app.browse"))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.pick_routing_rule_dir(id_pick.clone(), w, cx);
                        }))
                        .render(palette),
                    )
                    .child(
                        IconBtn::new(SharedString::from(format!("rr-rm-{idx}")), IconName::X)
                            .input_addon()
                            .danger()
                            .tooltip(t.t("task.delete-task"))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.draft.routing_rules.retain(|r| r.id != id_rm);
                                cx.notify();
                            }))
                            .render(palette),
                    );
                list = list.child(row);
            }
        }

        section_card(
            SectionHeaderSpec {
                icon: IconName::Funnel,
                title: t.t("preferences.task-routing-rules"),
                subtitle: Some(t.t("preferences.task-routing-rules-tips")),
                highlighted: self.is_highlighted("preferences.task-routing-rules"),
                action: Some(add_btn),
            },
            list,
            palette,
            cx,
        )
    }

    fn render_basic_transfer_section(
        &self,
        narrow: bool,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let limited = cfg_str(&self.config, "engine-mode", "MAX").eq_ignore_ascii_case("LIMIT");
        let speed_toggle = toggle_row(
            "sw-speed-limit",
            t.t("preferences.speed-limit-enabled"),
            Some(t.t("preferences.speed-limit-enabled-description")),
            limited,
            palette,
            cx,
            cx.listener(|v, val: &bool, w, cx| {
                let next = if *val { "LIMIT" } else { "MAX" };
                v.save_immediate_patch(json!({ "engine-mode": next }), w, cx);
            }),
        );

        let ul_field = field_column_icon(
            IconName::ArrowUp,
            t.t("preferences.transfer-speed-upload"),
            None,
            h_flex()
                .flex_row_dir(cx)
                .w_full()
                .items_center()
                .gap(gap::PEER)
                .child(
                    div()
                        .id("pref-ul-limit-box")
                        .flex_1()
                        .min_w_0()
                        .test_support()
                        .child(control_input(&self.basic_inputs.ul_limit, palette, cx)),
                )
                .child(
                    div()
                        .w(px(90.))
                        .flex_shrink_0()
                        .child(control_select(&self.basic_selects.ul_unit)),
                )
                .into_any_element(),
            palette,
            cx,
        );
        let dl_field = field_column_icon(
            IconName::ArrowDown,
            t.t("preferences.transfer-speed-download"),
            None,
            h_flex()
                .flex_row_dir(cx)
                .w_full()
                .items_center()
                .gap(gap::PEER)
                .child(
                    div()
                        .id("pref-dl-limit-box")
                        .flex_1()
                        .min_w_0()
                        .test_support()
                        .child(control_input(&self.basic_inputs.dl_limit, palette, cx)),
                )
                .child(
                    div()
                        .w(px(90.))
                        .flex_shrink_0()
                        .child(control_select(&self.basic_selects.dl_unit)),
                )
                .into_any_element(),
            palette,
            cx,
        );
        let limits_group = if narrow {
            v_flex()
                .w_full()
                .gap(gap::GROUP)
                .child(ul_field)
                .child(dl_field)
        } else {
            fields_row(cx).child(ul_field).child(dl_field)
        };

        section_card(
            SectionHeaderSpec {
                icon: IconName::ArrowRightLeft,
                title: t.t("preferences.transfer-settings"),
                subtitle: None,
                highlighted: self.is_highlighted("preferences.speed-limit-enabled")
                    || self.is_highlighted("preferences.transfer-speed-upload")
                    || self.is_highlighted("preferences.transfer-speed-download"),
                action: None,
            },
            v_flex()
                .w_full()
                .gap(gap::GROUP)
                .child(speed_toggle)
                .child(limits_group),
            palette,
            cx,
        )
    }

    fn render_seeding_controls(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let enabled = self.draft.flag("enable-seeding");
        let mut controls = v_flex().w_full().gap(gap::PEER).child(toggle_row(
            "sw-enable-seeding",
            t.t("preferences.enable-seeding"),
            None,
            enabled,
            palette,
            cx,
            cx.listener(|v, val: &bool, _, cx| {
                v.draft.set_flag("enable-seeding", *val);
                cx.notify();
            }),
        ));
        if !enabled {
            return controls;
        }
        controls = controls.child(self.draft_checkbox_row(
            "cb-keep-seeding",
            "keep-seeding",
            t.t("preferences.keep-seeding"),
            None,
            palette,
            cx,
        ));
        if self.draft.flag("keep-seeding") {
            return controls;
        }
        controls
            .child(
                fields_row(cx)
                    .id("pref-seeding-limits")
                    .test_support()
                    .child(field_column(
                        t.t("preferences.seed-ratio"),
                        None,
                        control_input(&self.basic_inputs.seed_ratio, palette, cx)
                            .into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        format!(
                            "{} ({})",
                            t.t("preferences.seed-time"),
                            t.t("preferences.seed-time-unit")
                        ),
                        None,
                        control_input(&self.basic_inputs.seed_time, palette, cx).into_any_element(),
                        palette,
                    )),
            )
            .child(
                div()
                    .text_size(sp(12.))
                    .text_color(palette.text_2)
                    .child(t.t("preferences.seeding-limits-hint")),
            )
    }

    fn render_basic_bt_section(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let body = v_flex()
            .w_full()
            .gap(gap::PEER)
            .child(self.draft_checkbox_row(
                "cb-bt-save-meta",
                "bt-save-metadata",
                t.t("preferences.bt-save-metadata"),
                None,
                palette,
                cx,
            ))
            .child(self.draft_checkbox_row(
                "cb-bt-force-enc",
                "bt-force-encryption",
                t.t("preferences.bt-force-encryption"),
                None,
                palette,
                cx,
            ))
            .child(self.render_seeding_controls(t, palette, cx));

        let body = body.child(field_column_icon(
            IconName::ArrowUp,
            t.t("preferences.bt-upload-rate-limit"),
            Some(t.t("preferences.bt-upload-rate-limit-tips")),
            h_flex()
                .flex_row_dir(cx)
                .w_full()
                .items_center()
                .gap(gap::PEER)
                .child(div().flex_1().min_w_0().child(control_input(
                    &self.basic_inputs.bt_ul_limit,
                    palette,
                    cx,
                )))
                .child(
                    div()
                        .w(px(90.))
                        .flex_shrink_0()
                        .child(control_select(&self.basic_selects.bt_ul_unit)),
                )
                .into_any_element(),
            palette,
            cx,
        ));

        section_card(
            SectionHeaderSpec {
                icon: IconName::Magnet,
                title: t.t("preferences.bt-settings"),
                subtitle: None,
                highlighted: self.is_highlighted("preferences.bt-save-metadata")
                    || self.is_highlighted("preferences.bt-force-encryption")
                    || self.is_highlighted("preferences.enable-seeding")
                    || self.is_highlighted("preferences.bt-upload-rate-limit"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_basic_task_manage_section(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let body = v_flex()
            .w_full()
            .gap(gap::PEER)
            .child(
                fields_row(cx)
                    .child(field_column(
                        t.t("preferences.max-concurrent-downloads"),
                        None,
                        control_input(&self.basic_inputs.max_concurrent, palette, cx)
                            .into_any_element(),
                        palette,
                    ))
                    .child(field_column(
                        t.t("preferences.connections-per-task"),
                        None,
                        control_input(&self.basic_inputs.split, palette, cx).into_any_element(),
                        palette,
                    )),
            )
            .child(self.render_basic_retry_and_low_speed(t, palette, cx))
            .child(self.render_basic_behavior_flags(t, palette, cx));

        section_card(
            SectionHeaderSpec {
                icon: IconName::ListChecks,
                title: t.t("preferences.task-manage"),
                subtitle: None,
                highlighted: self.is_highlighted("preferences.max-concurrent-downloads")
                    || self.is_highlighted("preferences.connections-per-task")
                    || self.is_highlighted("preferences.auto-retry")
                    || self.is_highlighted("preferences.auto-detect-low-speed-tasks")
                    || self.is_highlighted("preferences.new-task-show-downloading")
                    || self.is_highlighted("preferences.task-completed-notify")
                    || self.is_highlighted("preferences.clipboard-watch")
                    || self.is_highlighted("preferences.prevent-sleep-while-downloading")
                    || self.is_highlighted("preferences.shutdown-when-complete")
                    || self.is_highlighted("preferences.no-confirm-before-delete-task")
                    || self.is_highlighted("preferences.use-remote-file-time")
                    || self.is_highlighted("preferences.auto-file-renaming"),
                action: None,
            },
            body,
            palette,
            cx,
        )
    }

    fn render_basic_retry_and_low_speed(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let auto_retry = self.draft.flag("auto-retry");
        let low_speed = self.draft.flag("auto-detect-low-speed-tasks");
        let mut col = v_flex()
            .w_full()
            .gap(gap::PEER)
            .child(self.draft_checkbox_row(
                "cb-auto-retry",
                "auto-retry",
                t.t("preferences.auto-retry"),
                None,
                palette,
                cx,
            ));
        if auto_retry {
            col = col.child(
                v_flex()
                    .w_full()
                    .p(inset::WELL)
                    .gap(gap::PEER)
                    .rounded(px(6.))
                    .bg(palette.surface_1)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        fields_row(cx)
                            .child(field_column(
                                t.t("preferences.auto-retry-strategy"),
                                None,
                                control_select(&self.basic_selects.retry_strategy)
                                    .into_any_element(),
                                palette,
                            ))
                            .child(field_column(
                                format!(
                                    "{} ({})",
                                    t.t("preferences.auto-retry-interval"),
                                    t.t("preferences.auto-retry-interval-unit")
                                ),
                                None,
                                control_input(&self.basic_inputs.retry_interval, palette, cx)
                                    .into_any_element(),
                                palette,
                            )),
                    )
                    .child(
                        fields_row(cx)
                            .child(field_column(
                                t.t("preferences.auto-retry-max-attempts"),
                                None,
                                control_input(&self.basic_inputs.retry_max_attempts, palette, cx)
                                    .into_any_element(),
                                palette,
                            ))
                            .child(field_column(
                                t.t("preferences.worker-max-retries"),
                                None,
                                control_input(&self.basic_inputs.worker_max_retries, palette, cx)
                                    .into_any_element(),
                                palette,
                            )),
                    ),
            );
        }
        col = col.child(self.draft_checkbox_row(
            "cb-low-speed",
            "auto-detect-low-speed-tasks",
            t.t("preferences.auto-detect-low-speed-tasks"),
            Some(t.t("preferences.auto-detect-low-speed-tasks-tips")),
            palette,
            cx,
        ));
        if low_speed {
            col = col.child(field_column(
                format!(
                    "{} ({})",
                    t.t("preferences.low-speed-threshold"),
                    t.t("preferences.low-speed-threshold-unit")
                ),
                None,
                narrow_control(
                    px(180.),
                    control_input(&self.basic_inputs.low_speed_threshold, palette, cx),
                    cx,
                ),
                palette,
            ));
        }
        col
    }

    fn render_basic_behavior_flags(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let clipboard_watch = self.draft.flag("clipboard-watch");
        let mut col = v_flex()
            .w_full()
            .gap(gap::PEER)
            .child(self.draft_checkbox_row(
                "cb-new-task-show",
                "new-task-show-downloading",
                t.t("preferences.new-task-show-downloading"),
                None,
                palette,
                cx,
            ))
            .child(self.draft_checkbox_row(
                "cb-task-notify",
                "task-notification",
                t.t("preferences.task-completed-notify"),
                None,
                palette,
                cx,
            ))
            .child(self.draft_checkbox_row(
                "cb-clipboard-watch",
                "clipboard-watch",
                t.t("preferences.clipboard-watch"),
                Some(t.t("preferences.clipboard-watch-tips")),
                palette,
                cx,
            ));
        if clipboard_watch {
            col = col.child(field_column(
                t.t("preferences.clipboard-watch-ext"),
                Some(t.t("preferences.clipboard-watch-ext-tips")),
                control_textarea(&self.basic_inputs.clipboard_extensions, palette)
                    .into_any_element(),
                palette,
            ));
        }
        col.child(self.draft_checkbox_row(
            "cb-prevent-sleep",
            "prevent-sleep-while-downloading",
            t.t("preferences.prevent-sleep-while-downloading"),
            Some(t.t("preferences.prevent-sleep-while-downloading-tips")),
            palette,
            cx,
        ))
        .child(self.draft_checkbox_row(
            "cb-shutdown-complete",
            "shutdown-when-complete",
            t.t("preferences.shutdown-when-complete"),
            Some(t.t("preferences.shutdown-when-complete-tips")),
            palette,
            cx,
        ))
        .child(self.draft_checkbox_row(
            "cb-no-confirm-delete",
            "no-confirm-before-delete-task",
            t.t("preferences.no-confirm-before-delete-task"),
            None,
            palette,
            cx,
        ))
        .child(self.draft_checkbox_row(
            "cb-remote-time",
            "use-remote-file-time",
            t.t("preferences.use-remote-file-time"),
            Some(t.t("preferences.use-remote-file-time-tips")),
            palette,
            cx,
        ))
        .child(self.draft_checkbox_row(
            "cb-auto-rename",
            "auto-file-renaming",
            t.t("preferences.auto-file-renaming"),
            Some(t.t("preferences.auto-file-renaming-tips")),
            palette,
            cx,
        ))
    }

    fn render_version_footer_card(&self, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let engine_ver = self
            .core
            .engine_version()
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or("—")
            .to_string();
        card_box(palette).p(inset::WELL).child(
            h_flex()
                .flex_row_dir(cx)
                .w_full()
                .items_center()
                .justify_between()
                .text_size(sp(11.5))
                .text_color(palette.text_3)
                .child(
                    div()
                        .font_family(mono_font_family())
                        .child(format!("Risuko v{APP_VERSION}")),
                )
                .child(
                    div()
                        .font_family(mono_font_family())
                        .child(format!("Engine v{engine_ver}")),
                ),
        )
    }

    pub(super) fn pick_default_directory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = prompt_directory(cx);
        let core = self.core.clone();
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(p) = paths.into_iter().next() {
                    let s = p.to_string_lossy().to_string();
                    let s_hist = s.clone();
                    let _ = core.record_history_directory(&s_hist).await;
                    let _ = this.update_in(cx, |v, w, cx| {
                        set_input_value(&v.basic_inputs.dir, &s, w, cx);
                        if let Ok(cfg) = v.core.get_config() {
                            v.config = cfg;
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn pick_category_directory(
        &mut self,
        category: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = prompt_directory(cx);
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(p) = paths.into_iter().next() {
                    let s = p.to_string_lossy().to_string();
                    let _ = this.update(cx, |v, cx| {
                        v.draft.category_dirs.insert(category, s);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn pick_routing_rule_dir(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let rx = prompt_directory(cx);
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(p) = paths.into_iter().next() {
                    let s = p.to_string_lossy().to_string();
                    let _ = this.update_in(cx, |v, w, cx| {
                        if let Some(rule) = v.draft.routing_rules.iter().find(|r| r.id == id) {
                            set_input_value(&rule.dir, &s, w, cx);
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }
}
