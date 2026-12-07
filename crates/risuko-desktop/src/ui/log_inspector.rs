use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AppContext as _, Context, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window,
};
use risuko_core::logging::{LogEntry, LogFileSummary};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use crate::shell::os_services;

use super::motion::{mo_enter, EnterPreset};
use super::theme::RisukoPalette;
use super::toast;
use super::widgets::{chip_btn, status_banner, IconBtn, UiBtn};
use super::BoxUiAction;

const MAX_RENDERED_LOG_ROWS: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    const ALL: [Self; 5] = [
        Self::Error,
        Self::Warn,
        Self::Info,
        Self::Debug,
        Self::Trace,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }

    fn label_key(self) -> &'static str {
        match self {
            Self::Error => "health.log-levels.error",
            Self::Warn => "health.log-levels.warn",
            Self::Info => "health.log-levels.info",
            Self::Debug => "health.log-levels.debug",
            Self::Trace => "health.log-levels.trace",
        }
    }

    fn entry_color(level: &str, palette: RisukoPalette) -> Hsla {
        match level.to_ascii_lowercase().as_str() {
            "error" => palette.danger,
            "warn" | "warning" => palette.warning,
            "info" => palette.primary,
            "debug" => palette.status_seeding,
            _ => palette.text_3,
        }
    }
}

pub struct LogInspectorView {
    core: Arc<RisukoCore>,
    files: Vec<LogFileSummary>,
    selected_file: Option<String>,
    level_filter: Option<LogLevel>,
    search_input: Entity<InputState>,
    entries: Vec<LogEntry>,
    error: Option<String>,
    truncated: bool,
    loading: bool,
    load_seq: u64,
    search_seq: u64,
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
        let sub = cx.subscribe_in(
            &search_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if !matches!(ev, InputEvent::Change) {
                    return;
                }
                this.search_seq = this.search_seq.wrapping_add(1);
                let seq = this.search_seq;
                cx.spawn_in(window, async move |ent, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(200))
                        .await;
                    let _ = ent.update_in(cx, |v, window, cx| {
                        if v.search_seq == seq {
                            v.fetch(false, window, cx);
                        }
                    });
                })
                .detach();
            },
        );
        Self {
            core,
            files: Vec::new(),
            selected_file: None,
            level_filter: None,
            search_input,
            entries: Vec::new(),
            error: None,
            truncated: false,
            loading: false,
            load_seq: 0,
            search_seq: 0,
            on_close,
            _sub: sub,
        }
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fetch(true, window, cx);
    }

    fn fetch(&mut self, refresh_files: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.load_seq = self.load_seq.wrapping_add(1);
        let seq = self.load_seq;
        let refresh_files = refresh_files || self.selected_file.is_none();
        let preferred = self.selected_file.clone();
        let levels = self.level_filter.map(|l| vec![l.as_str().to_string()]);
        let query = self.search_input.read(cx).value().to_string();
        self.loading = true;
        self.error = None;
        cx.notify();

        toast::spawn_core_result(
            &self.core,
            move |core| async move {
                tokio::task::spawn_blocking(move || -> Result<_, String> {
                    let files = if refresh_files {
                        Some(core.list_log_files()?)
                    } else {
                        None
                    };
                    let selected = match &files {
                        Some(list) => preferred
                            .filter(|sel| list.iter().any(|f| f.name == *sel))
                            .or_else(|| list.first().map(|f| f.name.clone())),
                        None => preferred,
                    };
                    let read = selected.as_deref().map(|name| {
                        let q = (!query.trim().is_empty()).then_some(query.as_str());
                        core.read_log_file(name, levels.as_deref(), q)
                    });
                    Ok((files, selected, read))
                })
                .await
                .map_err(|e| e.to_string())?
            },
            window,
            cx,
            move |v, res, window, cx| {
                if v.load_seq != seq {
                    return;
                }
                v.loading = false;
                let t = v.core.i18n();
                match res {
                    Ok((files, selected, read)) => {
                        if let Some(list) = files {
                            v.files = list;
                        }
                        v.selected_file = selected;
                        match read {
                            Some(Ok(data)) => {
                                v.entries = data.entries;
                                v.truncated = data.truncated;
                                v.error = None;
                            }
                            Some(Err(e)) => {
                                v.entries.clear();
                                v.truncated = false;
                                let msg = t.t_args("health.logs-error", &[("error", &e)]);
                                toast::error(msg.clone(), window, cx);
                                v.error = Some(msg);
                            }
                            None => {
                                v.entries.clear();
                                v.truncated = false;
                                v.error = None;
                            }
                        }
                    }
                    Err(e) => {
                        v.entries.clear();
                        v.truncated = false;
                        let msg = t.t_args("health.logs-error", &[("error", &e)]);
                        toast::error(msg.clone(), window, cx);
                        v.error = Some(msg);
                    }
                }
                cx.notify();
            },
        );
    }
    fn render_header(
        &self,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let log_dir = self.core.paths.log_dir.clone();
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
                        UiBtn::new("log-refresh-btn", t.t("health.logs-refresh"))
                            .icon(IconName::RefreshCw)
                            .loading(self.loading)
                            .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx)))
                            .render(palette, cx),
                    )
                    .child(
                        UiBtn::new("log-open-folder", t.t("health.fixes.open-log-dir"))
                            .icon(IconName::FolderOpen)
                            .on_click(move |_, window, cx| {
                                if let Err(e) = os_services::open_path(&log_dir) {
                                    toast::error(e, window, cx);
                                }
                            })
                            .render(palette, cx),
                    )
                    .when(self.on_close.is_some(), |r| {
                        r.child(
                            IconBtn::new("log-modal-close", IconName::X)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(cb) = &this.on_close {
                                        cb(window, cx);
                                    }
                                }))
                                .render(palette),
                        )
                    }),
            )
    }
}

impl Render for LogInspectorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();

        let mut file_chips = h_flex().gap(px(5.)).flex_wrap();
        for f in self.files.iter().take(10) {
            let name = f.name.clone();
            let active = self.selected_file.as_deref() == Some(name.as_str());
            file_chips = file_chips.child(chip_btn(
                SharedString::from(format!("log-file-{name}")),
                format!("{} ({})", f.name, bytes_to_size(f.size)),
                active,
                false,
                palette,
                cx.listener(move |this, _, window, cx| {
                    this.selected_file = Some(name.clone());
                    this.fetch(false, window, cx);
                }),
            ));
        }

        let mut lvl_bar = h_flex().gap(px(4.)).child(chip_btn(
            "log-lvl-all",
            t.t("health.logs-all-levels"),
            self.level_filter.is_none(),
            false,
            palette,
            cx.listener(|this, _, window, cx| {
                this.level_filter = None;
                this.fetch(false, window, cx);
            }),
        ));
        for lvl in LogLevel::ALL {
            lvl_bar = lvl_bar.child(chip_btn(
                SharedString::from(format!("log-lvl-{}", lvl.as_str())),
                t.t(lvl.label_key()),
                self.level_filter == Some(lvl),
                false,
                palette,
                cx.listener(move |this, _, window, cx| {
                    this.level_filter = Some(lvl);
                    this.fetch(false, window, cx);
                }),
            ));
        }

        let display_truncated = self.truncated || self.entries.len() > MAX_RENDERED_LOG_ROWS;
        let rows = render_log_rows(
            &self.entries,
            self.files.is_empty(),
            self.loading,
            &t,
            palette,
        );

        v_flex()
            .size_full()
            .p(px(20.))
            .gap(px(12.))
            .bg(palette.bg)
            .child(self.render_header(&t, palette, cx))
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
            .when_some(self.error.clone(), |col, msg| {
                col.child(status_banner(msg, true, palette))
            })
            .when(display_truncated, |col| {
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
                    self.level_filter.map_or("all", LogLevel::as_str)
                )),
                EnterPreset::Fade,
                cx,
            ))
    }
}

fn render_log_rows(
    entries: &[LogEntry],
    no_files: bool,
    loading: bool,
    t: &risuko_core::i18n::I18n,
    palette: RisukoPalette,
) -> impl IntoElement {
    let mut rows = v_flex()
        .id("log-entries-scroll")
        .flex_1()
        .overflow_y_scroll()
        .rounded(px(8.))
        .bg(palette.surface_1)
        .border_1()
        .border_color(palette.border);

    let start_idx = entries.len().saturating_sub(MAX_RENDERED_LOG_ROWS);
    for entry in &entries[start_idx..] {
        let lvl_col = LogLevel::entry_color(&entry.level, palette);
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
    if entries.is_empty() {
        let msg = if loading {
            t.t("health.logs-loading")
        } else if no_files {
            t.t("health.logs-no-files")
        } else {
            t.t("health.logs-empty")
        };
        rows = rows.child(
            div()
                .p(px(24.))
                .text_size(px(12.5))
                .text_color(palette.text_3)
                .child(msg),
        );
    }
    rows
}
