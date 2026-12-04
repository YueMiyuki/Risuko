use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::{
    div, px, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::logging::{LogEntry, LogFileSummary};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use crate::shell::os_services;

use super::theme::RisukoPalette;

pub struct LogInspectorView {
    core: Arc<RisukoCore>,
    files: Vec<LogFileSummary>,
    selected_file: Option<String>,
    level_filter: Option<String>,
    search_input: Entity<InputState>,
    entries: Vec<LogEntry>,
    truncated: bool,
}

impl LogInspectorView {
    pub fn new(core: Arc<RisukoCore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter logs..."));
        let mut view = Self {
            core,
            files: Vec::new(),
            selected_file: None,
            level_filter: None,
            search_input,
            entries: Vec::new(),
            truncated: false,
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
        let levels: &[(&str, Option<&str>)] = &[
            ("All", None),
            ("ERROR", Some("ERROR")),
            ("WARN", Some("WARN")),
            ("INFO", Some("INFO")),
            ("DEBUG", Some("DEBUG")),
        ];

        let mut file_chips = h_flex().gap_1().flex_wrap();
        for f in self.files.iter().take(8) {
            let name = f.name.clone();
            let active = self.selected_file.as_deref() == Some(name.as_str());
            file_chips = file_chips.child(
                div()
                    .id(SharedString::from(format!("log-file-{name}")))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .text_xs()
                    .bg(if active {
                        palette.primary
                    } else {
                        palette.surface_2
                    })
                    .text_color(if active {
                        gpui_kit::white()
                    } else {
                        palette.text_1
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_file = Some(name.clone());
                        this.load_entries(cx);
                    }))
                    .child(format!("{} ({})", f.name, bytes_to_size(f.size))),
            );
        }

        let mut lvl_bar = h_flex().gap_1();
        for &(lbl, val) in levels {
            let active = self.level_filter.as_deref() == val;
            let val_owned = val.map(str::to_string);
            lvl_bar = lvl_bar.child(
                div()
                    .id(SharedString::from(format!("log-lvl-{lbl}")))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .text_xs()
                    .bg(if active {
                        palette.surface_2
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .text_color(if active {
                        palette.primary
                    } else {
                        palette.text_2
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.level_filter = val_owned.clone();
                        this.load_entries(cx);
                    }))
                    .child(lbl),
            );
        }

        let mut rows = v_flex()
            .id("log-entries-scroll")
            .flex_1()
            .overflow_y_scroll()
            .gap_1()
            .p_2()
            .rounded_lg()
            .bg(palette.surface_1)
            .border_1()
            .border_color(palette.border);

        for entry in &self.entries {
            let lvl_col = match entry.level.as_str() {
                "ERROR" => palette.danger,
                "WARN" => palette.warning,
                "INFO" => palette.primary,
                _ => palette.text_2,
            };
            rows = rows.child(
                h_flex()
                    .gap_2()
                    .text_xs()
                    .child(
                        div()
                            .w(px(46.))
                            .font_semibold()
                            .text_color(lvl_col)
                            .child(entry.level.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_color(palette.text_1)
                            .child(entry.message.clone()),
                    ),
            );
        }
        if self.entries.is_empty() {
            rows = rows.child(
                div()
                    .text_xs()
                    .text_color(palette.text_2)
                    .child("No matching log entries"),
            );
        }

        let log_dir = self.core.paths.log_dir.clone();

        v_flex()
            .flex_1()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(lvl_bar)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().w(px(220.)).child(Input::new(&self.search_input)))
                            .child(
                                Button::new("log-apply-filter")
                                    .primary()
                                    .small()
                                    .label("Filter")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.load_entries(cx);
                                    })),
                            )
                            .child(
                                Button::new("log-open-folder")
                                    .small()
                                    .icon(IconName::FolderOpen)
                                    .label("Open Folder")
                                    .on_click(move |_, _, _| {
                                        let _ = os_services::open_path(&log_dir);
                                    }),
                            ),
                    ),
            )
            .child(file_chips)
            .child(rows)
    }
}
