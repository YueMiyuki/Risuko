use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{h_flex, v_flex, Icon, IndexPath, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AppContext as _, Context, Div, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::logging::{LogEntry, LogFileSummary};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use crate::shell::os_services;
use crate::ui::spacing::{gap, inset};

use super::motion::spinning_icon;
use super::theme::{mono_font_family, sp, tabular_nums, RisukoPalette};
use super::toast;
use super::widgets::{field_box, status_banner, IconBtn, UiBtn};
use super::{search_input, BoxUiAction, Choice};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    const ALL: [Self; 5] = [
        Self::Trace,
        Self::Debug,
        Self::Info,
        Self::Warn,
        Self::Error,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }

    fn label_key(self) -> &'static str {
        match self {
            Self::Trace => "health.log-levels.trace",
            Self::Debug => "health.log-levels.debug",
            Self::Info => "health.log-levels.info",
            Self::Warn => "health.log-levels.warn",
            Self::Error => "health.log-levels.error",
        }
    }

    fn from_raw(level: &str) -> Option<Self> {
        match level.to_ascii_lowercase().as_str() {
            "trace" => Some(Self::Trace),
            "debug" => Some(Self::Debug),
            "info" => Some(Self::Info),
            "warn" | "warning" => Some(Self::Warn),
            "error" => Some(Self::Error),
            _ => None,
        }
    }

    fn entry_color(level: &str, palette: RisukoPalette) -> Hsla {
        match level.to_ascii_lowercase().as_str() {
            "error" => palette.danger,
            "warn" | "warning" => palette.warning,
            "info" => palette.primary,
            _ => palette.text_3,
        }
    }
}

pub struct LogInspectorView {
    core: Arc<RisukoCore>,
    files: Vec<LogFileSummary>,
    selected_file: Option<String>,
    level_filter: Option<LogLevel>,
    file_select: Entity<SelectState<Vec<Choice<String>>>>,
    level_select: Entity<SelectState<Vec<Choice<Option<LogLevel>>>>>,
    search_input: Entity<InputState>,
    debounced_query: String,
    entries: Vec<LogEntry>,
    error: Option<String>,
    truncated: bool,
    loading: bool,
    load_seq: u64,
    search_seq: u64,
    last_locale: String,
    on_close: Option<BoxUiAction>,
    _subs: Vec<Subscription>,
}

fn level_choices(t: &I18n) -> Vec<Choice<Option<LogLevel>>> {
    let mut out = vec![Choice(t.t("health.logs-all-levels"), None)];
    for lvl in LogLevel::ALL {
        out.push(Choice(t.t(lvl.label_key()), Some(lvl)));
    }
    out
}

fn file_choices(files: &[LogFileSummary]) -> Vec<Choice<String>> {
    files
        .iter()
        .map(|f| {
            Choice(
                format!("{} · {}", f.name, bytes_to_size(f.size)),
                f.name.clone(),
            )
        })
        .collect()
}

impl LogInspectorView {
    pub fn new(
        core: Arc<RisukoCore>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_close: Option<BoxUiAction>,
    ) -> Self {
        let t = core.i18n();
        let locale = t.locale().to_string();
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t.t("health.logs-search-placeholder"))
        });
        let file_select =
            cx.new(|cx| SelectState::new(Vec::<Choice<String>>::new(), None, window, cx));
        let level_select = cx
            .new(|cx| SelectState::new(level_choices(&t), Some(IndexPath::default()), window, cx));

        let sub_search = cx.subscribe_in(
            &search_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if !matches!(ev, InputEvent::Change) {
                    return;
                }
                let trimmed = this.search_input.read(cx).value().trim().to_lowercase();
                this.search_seq = this.search_seq.wrapping_add(1);
                if trimmed.is_empty() {
                    this.debounced_query.clear();
                    cx.notify();
                    return;
                }
                let seq = this.search_seq;
                cx.spawn_in(window, async move |ent, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(120))
                        .await;
                    let _ = ent.update(cx, |v, cx| {
                        if v.search_seq == seq {
                            v.debounced_query = trimmed;
                            cx.notify();
                        }
                    });
                })
                .detach();
            },
        );
        let sub_file = cx.subscribe_in(
            &file_select,
            window,
            |this, _, ev: &SelectEvent<Vec<Choice<String>>>, window, cx| {
                if let SelectEvent::Confirm(Some(name)) = ev {
                    if this.selected_file.as_deref() != Some(name.as_str()) {
                        this.selected_file = Some(name.clone());
                        this.fetch(false, window, cx);
                    }
                }
            },
        );
        let sub_level = cx.subscribe_in(
            &level_select,
            window,
            |this, _, ev: &SelectEvent<Vec<Choice<Option<LogLevel>>>>, window, cx| {
                if let SelectEvent::Confirm(Some(lvl)) = ev {
                    if this.level_filter != *lvl {
                        this.level_filter = *lvl;
                        if this.selected_file.is_some() {
                            this.fetch(false, window, cx);
                        }
                    }
                }
            },
        );

        Self {
            core,
            files: Vec::new(),
            selected_file: None,
            level_filter: None,
            file_select,
            level_select,
            search_input,
            debounced_query: String::new(),
            entries: Vec::new(),
            error: None,
            truncated: false,
            loading: false,
            load_seq: 0,
            search_seq: 0,
            last_locale: locale,
            on_close,
            _subs: vec![sub_search, sub_file, sub_level],
        }
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fetch(true, window, cx);
    }

    fn sync_locale(&mut self, t: &I18n, window: &mut Window, cx: &mut Context<Self>) {
        if self.last_locale == t.locale() {
            return;
        }
        self.last_locale = t.locale().to_string();
        let choices = level_choices(t);
        let cur = self.level_filter;
        self.level_select.update(cx, |sel, cx| {
            sel.set_items(choices, window, cx);
            sel.set_selected_value(&cur, window, cx);
        });
        let ph = t.t("health.logs-search-placeholder");
        self.search_input
            .update(cx, |s, cx| s.set_placeholder(ph, window, cx));
    }

    fn fetch(&mut self, refresh_files: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.load_seq = self.load_seq.wrapping_add(1);
        let seq = self.load_seq;
        let refresh_files = refresh_files || self.selected_file.is_none();
        let preferred = self.selected_file.clone();
        let levels = self.level_filter.map(|l| vec![l.as_str().to_string()]);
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
                    let read = selected
                        .as_deref()
                        .map(|name| core.read_log_file(name, levels.as_deref(), None));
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
                            let items = file_choices(&list);
                            v.files = list;
                            v.file_select.update(cx, |sel, cx| {
                                sel.set_items(items, window, cx);
                                if let Some(ref name) = selected {
                                    sel.set_selected_value(name, window, cx);
                                }
                            });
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
                        v.error = Some(msg);
                    }
                }
                cx.notify();
            },
        );
    }

    fn filtered_entries(&self) -> Vec<&LogEntry> {
        if self.debounced_query.is_empty() {
            return self.entries.iter().collect();
        }
        let q = &self.debounced_query;
        self.entries
            .iter()
            .filter(|entry| {
                entry.raw.to_lowercase().contains(q) || entry.message.to_lowercase().contains(q)
            })
            .collect()
    }

    fn render_header(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let log_dir = self.core.log_dir.clone();
        h_flex()
            .flex_row_dir(cx)
            .justify_between()
            .items_center()
            .pb(inset::WELL)
            .border_b_1()
            .border_color(palette.border)
            .child(
                div()
                    .text_size(sp(15.))
                    .font_semibold()
                    .text_color(palette.text_1)
                    .child(t.t("health.logs-title")),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .gap(gap::PEER)
                    .items_center()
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
                                .tooltip(t.t("window.close"))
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

    fn render_toolbar(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let file_disabled = self.loading || self.files.is_empty();
        h_flex()
            .flex_row_dir(cx)
            .items_end()
            .flex_wrap()
            .gap(gap::PEER)
            .child(
                div().w(px(230.)).child(field_box(
                    t.t("health.logs-file"),
                    Select::new(&self.file_select)
                        .small()
                        .w_full()
                        .h(px(30.))
                        .py_0()
                        .disabled(file_disabled)
                        .placeholder(t.t("health.logs-no-files")),
                    palette,
                )),
            )
            .child(
                div().w(px(160.)).child(field_box(
                    t.t("health.logs-level"),
                    Select::new(&self.level_select)
                        .small()
                        .w_full()
                        .h(px(30.))
                        .py_0()
                        .disabled(self.loading),
                    palette,
                )),
            )
            .child(div().flex_1().min_w(px(200.)).child(field_box(
                t.t("health.logs-search"),
                search_input(&self.search_input, palette, 30.).bg(palette.bg),
                palette,
            )))
            .child(
                UiBtn::new("log-refresh-btn", t.t("health.logs-refresh"))
                    .height_px(30.)
                    .icon(IconName::RefreshCw)
                    .loading(self.loading)
                    .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx)))
                    .render(palette, cx),
            )
    }
}

impl Render for LogInspectorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        self.sync_locale(&t, window, cx);
        let filtered = self.filtered_entries();
        let mono = mono_font_family();

        let body = if let Some(ref msg) = self.error {
            status_banner(msg.clone(), true, palette).into_any_element()
        } else if self.loading && self.entries.is_empty() {
            render_log_state(
                spinning_icon(
                    IconName::RefreshCw,
                    px(16.),
                    palette.text_3,
                    "log-load-spin",
                    cx,
                ),
                t.t("health.logs-loading"),
                palette,
            )
            .into_any_element()
        } else if self.files.is_empty() {
            render_log_state(
                Icon::new(IconName::FileText)
                    .size(px(18.))
                    .text_color(palette.text_3)
                    .into_any_element(),
                t.t("health.logs-no-files"),
                palette,
            )
            .into_any_element()
        } else if filtered.is_empty() {
            render_log_state(
                Icon::new(IconName::Search)
                    .size(px(18.))
                    .text_color(palette.text_3)
                    .into_any_element(),
                t.t("health.logs-empty"),
                palette,
            )
            .into_any_element()
        } else {
            render_log_rows(&filtered, &self.core, &t, mono, palette).into_any_element()
        };

        v_flex()
            .size_full()
            .p(inset::DIALOG)
            .gap(gap::GROUP)
            .bg(palette.bg)
            .child(self.render_header(&t, palette, cx))
            .child(self.render_toolbar(&t, palette, cx))
            .child(v_flex().flex_1().min_h_0().child(body))
            .when(self.truncated, |col| {
                col.child(
                    div()
                        .text_size(sp(11.))
                        .text_color(palette.text_3)
                        .child(t.t("health.logs-truncated")),
                )
            })
            .when(self.on_close.is_some(), |col| {
                col.child(
                    h_flex()
                        .flex_row_dir(cx)
                        .justify_end()
                        .pt(gap::BOUND)
                        .child(
                            UiBtn::new("log-footer-close", t.t("window.close"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(cb) = &this.on_close {
                                        cb(window, cx);
                                    }
                                }))
                                .render(palette, cx),
                        ),
                )
            })
    }
}

fn render_log_state(icon: gpui_kit::AnyElement, label: String, palette: RisukoPalette) -> Div {
    h_flex()
        .flex_1()
        .min_h(px(140.))
        .items_center()
        .justify_center()
        .gap(gap::PEER)
        .rounded(px(6.))
        .border_1()
        .border_color(palette.border)
        .bg(palette.surface_1)
        .text_size(sp(13.))
        .text_color(palette.text_3)
        .child(icon)
        .child(label)
}

fn render_log_rows(
    entries: &[&LogEntry],
    core: &Arc<RisukoCore>,
    t: &I18n,
    mono: &'static str,
    palette: RisukoPalette,
) -> impl IntoElement {
    let mut rows = v_flex()
        .id("log-entries-scroll")
        .size_full()
        .rounded(px(6.))
        .bg(palette.surface_1)
        .border_1()
        .border_color(palette.border)
        .font_family(mono);

    let copied_msg = t.t("share.copied");
    for entry in entries {
        let lvl_col = LogLevel::entry_color(&entry.level, palette);
        let lvl_label = LogLevel::from_raw(&entry.level)
            .map(|l| t.t(l.label_key()).to_uppercase())
            .unwrap_or_else(|| t.t("health.log-levels.unknown").to_uppercase());
        let msg = if entry.message.is_empty() {
            entry.raw.clone()
        } else {
            entry.message.clone()
        };
        let raw_cp = entry.raw.clone();
        let ok_cp = copied_msg.clone();
        let core_cp = core.clone();
        rows = rows.child(
            h_flex()
                .id(SharedString::from(format!("log-row-{}", entry.line)))
                .px(inset::WELL)
                .py(inset::CHIP)
                .border_b_1()
                .border_color(palette.border.opacity(0.6))
                .gap(gap::PEER)
                .items_start()
                .cursor_pointer()
                .hover(|s| s.bg(palette.surface_2))
                .on_click(move |_, window, cx| {
                    toast::copy_text(&core_cp, raw_cp.clone(), ok_cp.clone(), window, cx);
                })
                .text_size(sp(11.))
                .child(
                    div()
                        .w(px(48.))
                        .flex_shrink_0()
                        .font_features(tabular_nums())
                        .text_color(palette.text_3)
                        .child(entry.line.to_string()),
                )
                .child(
                    div()
                        .w(px(60.))
                        .flex_shrink_0()
                        .font_bold()
                        .text_color(lvl_col)
                        .child(lvl_label),
                )
                .when_some(entry.timestamp.clone(), |row, ts| {
                    row.child(
                        div()
                            .min_w(px(136.))
                            .flex_shrink_0()
                            .font_features(tabular_nums())
                            .text_color(palette.text_3)
                            .child(ts),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w(px(320.))
                        .text_color(palette.text_1)
                        .child(msg),
                ),
        );
    }
    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .child(rows.overflow_scrollbar())
}
