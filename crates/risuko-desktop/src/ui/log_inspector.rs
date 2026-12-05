use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window,
};
use risuko_core::logging::{LogEntry, LogFileSummary};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use crate::shell::os_services;

use super::motion::{mo_enter, EnterPreset};
use super::theme::RisukoPalette;
use super::BoxUiAction;

pub struct LogInspectorView {
    core: Arc<RisukoCore>,
    files: Vec<LogFileSummary>,
    selected_file: Option<String>,
    level_filter: Option<String>,
    search_input: Entity<InputState>,
    entries: Vec<LogEntry>,
    truncated: bool,
    on_close: Option<BoxUiAction>,
    _sub: Subscription,
}

impl LogInspectorView {
    pub fn new(
        core: Arc<RisukoCore>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_close: Option<BoxUiAction>,
    ) -> Self {
        let ph = core.i18n().t("health.logs-search-placeholder");
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder(ph));
        let sub = cx.subscribe_in(&search_input, window, |this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                this.load_entries(cx);
            }
        });
        let mut view = Self {
            core,
            files: Vec::new(),
            selected_file: None,
            level_filter: None,
            search_input,
            entries: Vec::new(),
            truncated: false,
            on_close,
            _sub: sub,
        };
        view.reload(cx);
        view
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.files = self.core.list_log_files().unwrap_or_default();
        if self.selected_file.is_none() {
            self.selected_file = self.files.first().map(|f| f.name.clone());
        }
        self.load_entries(cx);
    }

    fn load_entries(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.selected_file.clone() else {
            self.entries.clear();
            cx.notify();
            return;
        };
        let query = self.search_input.read(cx).value().to_string();
        let search_opt = (!query.trim().is_empty()).then_some(query.as_str());
        let levels: Option<Vec<String>> = self.level_filter.clone().map(|l| vec![l]);
        if let Ok(res) = self
            .core
            .read_log_file(&name, levels.as_deref(), search_opt)
        {
            self.entries = res.entries;
            self.truncated = res.truncated;
        }
        cx.notify();
    }
}

impl Render for LogInspectorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let levels: &[(&str, &str, Option<&str>)] = &[
            ("all", "health.logs-all-levels", None),
            ("error", "health.log-levels.error", Some("ERROR")),
            ("warn", "health.log-levels.warn", Some("WARN")),
            ("info", "health.log-levels.info", Some("INFO")),
            ("debug", "health.log-levels.debug", Some("DEBUG")),
            ("trace", "health.log-levels.trace", Some("TRACE")),
        ];

        let mut file_chips = h_flex().gap(px(5.)).flex_wrap();
        for f in self.files.iter().take(10) {
            let name = f.name.clone();
            let active = self.selected_file.as_deref() == Some(name.as_str());
            file_chips = file_chips.child(
                h_flex()
                    .id(SharedString::from(format!("log-file-{name}")))
                    .h(px(26.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .bg(if active {
                        palette.primary_soft
                    } else {
                        palette.surface_2
                    })
                    .text_color(if active {
                        palette.primary
                    } else {
                        palette.text_2
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_file = Some(name.clone());
                        this.load_entries(cx);
                    }))
                    .child(format!("{} ({})", f.name, bytes_to_size(f.size))),
            );
        }

        let mut lvl_bar = h_flex().gap(px(3.));
        for &(id, key, val) in levels {
            let active = self.level_filter.as_deref() == val;
            let val_owned = val.map(str::to_string);
            lvl_bar = lvl_bar.child(
                h_flex()
                    .id(SharedString::from(format!("log-lvl-{id}")))
                    .h(px(26.))
                    .px(px(8.))
                    .rounded(px(6.))
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .bg(if active {
                        palette.primary_soft
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .text_color(if active {
                        palette.primary
                    } else {
                        palette.text_2
                    })
                    .hover(|s| s.bg(palette.surface_2))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.level_filter = val_owned.clone();
                        this.load_entries(cx);
                    }))
                    .child(t.t(key)),
            );
        }

        let mut rows = v_flex()
            .id("log-entries-scroll")
            .flex_1()
            .overflow_y_scroll()
            .rounded(px(8.))
            .bg(palette.surface_1)
            .border_1()
            .border_color(palette.border);

        for entry in &self.entries {
            let lvl_col = match entry.level.as_str() {
                "ERROR" => palette.danger,
                "WARN" => palette.warning,
                "INFO" => palette.primary,
                "DEBUG" => palette.status_seeding,
                _ => palette.text_3,
            };
            rows = rows.child(
                h_flex()
                    .px(px(10.))
                    .py(px(4.))
                    .border_b_1()
                    .border_color(palette.border)
                    .gap(px(10.))
                    .text_size(px(11.5))
                    .child(
                        div()
                            .w(px(44.))
                            .flex_shrink_0()
                            .text_color(palette.text_3)
                            .child(entry.line.to_string()),
                    )
                    .child(
                        div()
                            .w(px(50.))
                            .flex_shrink_0()
                            .font_semibold()
                            .text_color(lvl_col)
                            .child(entry.level.clone()),
                    )
                    .child(
                        div()
                            .w(px(148.))
                            .flex_shrink_0()
                            .text_color(palette.text_3)
                            .truncate()
                            .child(entry.timestamp.clone().unwrap_or_default()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(palette.text_1)
                            .child(entry.message.clone()),
                    ),
            );
        }
        if self.files.is_empty() {
            rows = rows.child(
                div()
                    .p(px(24.))
                    .text_size(px(12.5))
                    .text_color(palette.text_3)
                    .child(t.t("health.logs-no-files")),
            );
        } else if self.entries.is_empty() {
            rows = rows.child(
                div()
                    .p(px(24.))
                    .text_size(px(12.5))
                    .text_color(palette.text_3)
                    .child(t.t("health.logs-empty")),
            );
        }

        let log_dir = self.core.paths.log_dir.clone();

        v_flex()
            .size_full()
            .p(px(20.))
            .gap(px(12.))
            .bg(palette.bg)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .pb(px(10.))
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child(t.t("health.logs-title")),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .items_center()
                            .child(
                                h_flex()
                                    .id("log-refresh-btn")
                                    .h(px(28.))
                                    .px(px(10.))
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(palette.border_strong)
                                    .items_center()
                                    .gap(px(5.))
                                    .cursor_pointer()
                                    .text_size(px(12.))
                                    .text_color(palette.text_1)
                                    .hover(|s| s.bg(palette.surface_2))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.reload(cx);
                                    }))
                                    .child(Icon::new(IconName::RefreshCw).size(px(12.)))
                                    .child(t.t("health.logs-refresh")),
                            )
                            .child(
                                h_flex()
                                    .id("log-open-folder")
                                    .h(px(28.))
                                    .px(px(10.))
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(palette.border_strong)
                                    .items_center()
                                    .gap(px(5.))
                                    .cursor_pointer()
                                    .text_size(px(12.))
                                    .text_color(palette.text_1)
                                    .hover(|s| s.bg(palette.surface_2))
                                    .on_click(move |_, _, _| {
                                        let _ = os_services::open_path(&log_dir);
                                    })
                                    .child(Icon::new(IconName::FolderOpen).size(px(12.)))
                                    .child(t.t("health.fixes.open-log-dir")),
                            )
                            .when(self.on_close.is_some(), |r| {
                                r.child(
                                    h_flex()
                                        .id("log-modal-close")
                                        .w(px(26.))
                                        .h(px(26.))
                                        .rounded_full()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .text_color(palette.text_3)
                                        .hover(|s| {
                                            s.bg(palette.surface_2).text_color(palette.text_1)
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            if let Some(cb) = &this.on_close {
                                                cb(window, cx);
                                            }
                                        }))
                                        .child(Icon::new(IconName::X).size(px(14.))),
                                )
                            }),
                    ),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap(px(10.))
                    .child(lvl_bar)
                    .child(
                        h_flex()
                            .w(px(240.))
                            .h(px(28.))
                            .px(px(8.))
                            .rounded(px(6.))
                            .bg(palette.surface_2)
                            .items_center()
                            .gap(px(5.))
                            .child(
                                Icon::new(IconName::Search)
                                    .size(px(12.))
                                    .text_color(palette.text_3),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(11.5))
                                    .child(Input::new(&self.search_input).appearance(false)),
                            ),
                    ),
            )
            .child(file_chips)
            .when(self.truncated, |col| {
                col.child(
                    div()
                        .text_size(px(11.))
                        .text_color(palette.warning)
                        .child(t.t("health.logs-truncated")),
                )
            })
            .child(mo_enter(
                v_flex().flex_1().min_h_0().child(rows),
                SharedString::from(format!(
                    "log-rows-{}-{}",
                    self.selected_file.as_deref().unwrap_or("none"),
                    self.level_filter.as_deref().unwrap_or("all")
                )),
                EnterPreset::Fade,
                cx,
            ))
    }
}
