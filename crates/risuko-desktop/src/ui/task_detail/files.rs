use std::collections::BTreeSet;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, relative, uniform_list, AnyElement, Context, Div, InteractiveElement as _,
    IntoElement as _, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::{bytes_to_size, calc_progress};

use super::TaskDetailPanel;
use crate::ui::model::{TaskFile, TaskItem, TaskStatus};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, tabular_nums, RisukoPalette};
use crate::ui::widgets::{IconBtn, FILE_TYPE_WIDTH};

pub(super) const VIDEO_AND_SUB_EXTS: &[&str] = &[
    "avi", "m3u8", "m4v", "mkv", "mov", "mp4", "mpg", "rmvb", "ts", "vob", "wmv", "ass", "idx",
    "smi", "srt", "ssa", "sst", "sub",
];
pub(super) const AUDIO_EXTS: &[&str] = &[
    "aac", "ape", "flac", "flav", "m4a", "mp3", "ogg", "wav", "wma",
];
pub(super) const IMAGE_EXTS: &[&str] = &[
    "ai", "bmp", "eps", "fig", "gif", "heic", "icn", "ico", "jpeg", "jpg", "png", "psd", "raw",
    "sketch", "svg", "tif", "tiff", "webp", "xd",
];
pub(super) const DOC_EXTS: &[&str] = &[
    "azw3", "csv", "doc", "docx", "epub", "key", "mobi", "numbers", "pages", "pdf", "ppt", "pptx",
    "txt", "xls", "xlsx", "md",
];

pub(super) fn replace_selection_by_exts(
    task: &TaskItem,
    exts: &[&str],
    selected: &mut BTreeSet<usize>,
) {
    *selected = task
        .files
        .iter()
        .filter(|f| exts.contains(&f.extension.as_str()))
        .map(|f| f.index)
        .collect();
}

fn render_file_row(
    f: &TaskFile,
    status: &TaskStatus,
    checked: bool,
    palette: RisukoPalette,
    cx: &mut Context<TaskDetailPanel>,
) -> Div {
    let idx = f.index;
    let pct = calc_progress(f.length, f.completed_length);
    let (percent, done) = if status.still_to_check(f) {
        ("—".to_string(), "—".to_string())
    } else {
        (format!("{pct:.1}"), bytes_to_size(f.completed_length))
    };
    let bar_col = if f.failed {
        palette.danger
    } else {
        palette.primary
    };
    let path_tip = SharedString::from(if f.path.is_empty() {
        f.name.clone()
    } else {
        f.path.clone()
    });
    v_flex()
        .rounded(px(5.))
        .overflow_hidden()
        .when(checked, |el| el.bg(palette.primary_soft.opacity(0.6)))
        .when(!checked, |el| el.hover(|s| s.bg(palette.surface_1)))
        .child(
            h_flex()
                .flex_row_dir(cx)
                .px(inset::CONTROL)
                .py(inset::CHIP)
                .items_center()
                .gap(gap::PEER)
                .text_size(sp(11.5))
                .font_features(tabular_nums())
                .child(
                    Checkbox::new(SharedString::from(format!("file-cb-{idx}")))
                        .checked(checked)
                        .on_click(cx.listener(move |this, val: &bool, _, cx| {
                            if *val {
                                this.selected_files.insert(idx);
                            } else {
                                this.selected_files.remove(&idx);
                            }
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("file-name-{idx}")))
                        .test_support()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .cursor_pointer()
                        .text_color(palette.text_1)
                        .tooltip(move |w, cx| Tooltip::new(path_tip.clone()).build(w, cx))
                        .tooltip_show_delay(Duration::from_millis(300))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.selected_files.remove(&idx) {
                                this.selected_files.insert(idx);
                            }
                            cx.notify();
                        }))
                        .child(f.name.clone()),
                )
                .child(
                    div()
                        .w(FILE_TYPE_WIDTH)
                        .flex_shrink_0()
                        .truncate()
                        .text_color(palette.text_3)
                        .child(f.extension.clone()),
                )
                .child(
                    div()
                        .w(px(40.))
                        .flex_shrink_0()
                        .text_end(cx)
                        .text_color(palette.text_2)
                        .child(percent),
                )
                .child(
                    div()
                        .w(px(64.))
                        .flex_shrink_0()
                        .text_end(cx)
                        .text_color(palette.text_2)
                        .child(done),
                )
                .child(
                    div()
                        .w(px(64.))
                        .flex_shrink_0()
                        .text_end(cx)
                        .text_color(palette.text_3)
                        .child(bytes_to_size(f.length)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row_dir(cx)
                .w_full()
                .h(px(2.))
                .bg(palette.border)
                .child(div().h_full().w(relative((pct / 100.0) as f32)).bg(bar_col)),
        )
}

fn render_files_toolbar(
    selected_files: &BTreeSet<usize>,
    task: &TaskItem,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<TaskDetailPanel>,
) -> Div {
    let all = selected_files.len() == task.files.len();
    let sel_total: u64 = task
        .files
        .iter()
        .filter(|f| all || selected_files.contains(&f.index))
        .map(|f| f.length)
        .sum();
    let summary = t.t_args(
        "task.selected-files-sum",
        &[
            ("selectedFilesCount", &selected_files.len().to_string()),
            ("selectedFilesTotalSize", &bytes_to_size(sel_total)),
        ],
    );
    let mut filter_btns = h_flex().flex_row_dir(cx).gap(gap::BOUND);
    for (id, icon, tip_key, exts) in [
        (
            "filter-video-files",
            IconName::Video,
            "task.filter-video",
            VIDEO_AND_SUB_EXTS,
        ),
        (
            "filter-audio-files",
            IconName::Headphones,
            "task.filter-audio",
            AUDIO_EXTS,
        ),
        (
            "filter-image-files",
            IconName::Image,
            "task.filter-image",
            IMAGE_EXTS,
        ),
        (
            "filter-doc-files",
            IconName::FileText,
            "task.filter-document",
            DOC_EXTS,
        ),
    ] {
        filter_btns = filter_btns.child(
            IconBtn::new(id, icon)
                .tooltip(t.t(tip_key))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(model) = &this.model {
                        replace_selection_by_exts(&model.task, exts, &mut this.selected_files);
                        cx.notify();
                    }
                }))
                .render(palette),
        );
    }
    h_flex()
        .flex_row_dir(cx)
        .pt(inset::CONTROL)
        .border_t_1()
        .border_color(palette.border)
        .items_center()
        .justify_between()
        .gap(gap::PEER)
        .flex_wrap()
        .child(filter_btns)
        .child(
            div()
                .text_size(sp(11.5))
                .font_features(tabular_nums())
                .text_color(palette.text_2)
                .child(summary),
        )
}

pub(super) fn render_files(
    selected_files: &BTreeSet<usize>,
    task: &TaskItem,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<TaskDetailPanel>,
) -> Div {
    let all_selected = !task.files.is_empty() && selected_files.len() == task.files.len();

    let header = h_flex()
        .flex_row_dir(cx)
        .px(inset::CONTROL)
        .py(inset::CONTROL)
        .border_b_1()
        .border_color(palette.border)
        .items_center()
        .gap(gap::PEER)
        .text_size(sp(11.))
        .font_medium()
        .text_color(palette.text_3)
        .child(
            Checkbox::new("detail-files-select-all")
                .checked(all_selected)
                .on_click(cx.listener(move |this, val: &bool, _, cx| {
                    if *val {
                        if let Some(model) = &this.model {
                            this.selected_files =
                                model.task.files.iter().map(|f| f.index).collect();
                        }
                    } else {
                        this.selected_files.clear();
                    }
                    cx.notify();
                })),
        )
        .child(div().flex_1().min_w_0().child(t.t("task.file-name")))
        .child(
            div()
                .w(FILE_TYPE_WIDTH)
                .flex_shrink_0()
                .truncate()
                .child(t.t("task.file-extension")),
        )
        .child(div().w(px(40.)).flex_shrink_0().text_end(cx).child("%"))
        .child(
            div()
                .w(px(64.))
                .flex_shrink_0()
                .truncate()
                .text_end(cx)
                .child(t.t("task.file-completed-size")),
        )
        .child(
            div()
                .w(px(64.))
                .flex_shrink_0()
                .truncate()
                .text_end(cx)
                .child(t.t("task.file-size")),
        );

    let rows: AnyElement = if task.files.len() > 60 {
        div()
            .w_full()
            .h(px(360.))
            .child(
                uniform_list(
                    "detail-files-vlist",
                    task.files.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        let pal = RisukoPalette::current(cx);
                        let Some(m) = this.model.as_ref() else {
                            return Vec::new();
                        };
                        let status = m.task.status.clone();
                        let files: Vec<_> = range
                            .filter_map(|ix| m.task.files.get(ix).cloned())
                            .collect();
                        files
                            .iter()
                            .map(|f| {
                                let checked = this.selected_files.contains(&f.index);
                                div()
                                    .w_full()
                                    .pb(gap::BOUND)
                                    .child(render_file_row(f, &status, checked, pal, cx))
                            })
                            .collect()
                    }),
                )
                .size_full(),
            )
            .into_any_element()
    } else {
        let mut list = v_flex().gap(gap::BOUND);
        for f in task.files.iter() {
            list = list.child(render_file_row(
                f,
                &task.status,
                selected_files.contains(&f.index),
                palette,
                cx,
            ));
        }
        list.into_any_element()
    };

    v_flex()
        .gap(gap::PEER)
        .child(header)
        .child(rows)
        .child(render_files_toolbar(selected_files, task, t, palette, cx))
}
