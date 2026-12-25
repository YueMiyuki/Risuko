use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::{
    canvas, div, fill, point, px, relative, size, App, Bounds, Div, Hsla, InteractiveElement as _,
    ParentElement as _, PathBuilder, Pixels, Styled as _, TestSupportExt as _,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::{
    bytes_to_size, bytes_to_size_precision, format_eta_localized, format_progress_percent,
};

use super::general::stat_tile;
use crate::ui::model::{TaskDetailModel, TaskItem, TaskStatus};
use crate::ui::spacing::gap;
use crate::ui::theme::{sp, tabular_nums, RisukoPalette};
use crate::ui::widgets::{card_box, progress_bar, ChartFrame};

const SPEED_HISTORY_WINDOW: usize = 60;
const SPEED_CHART_HEIGHT: f32 = 104.0;
const SPEED_CHART_BOTTOM_PAD: f32 = 4.0;

fn series_point_y(frame: &ChartFrame, val: u64, scale_max: u64) -> Pixels {
    let norm = (val as f32 / scale_max.max(1) as f32).clamp(0.0, 1.0);
    frame.plot_top + px(frame.plot_h * (1.0 - norm))
}

fn paint_aligned_series(
    frame: &ChartFrame,
    values: &[u64],
    scale_max: u64,
    color: Hsla,
    window: &mut gpui_kit::Window,
) {
    if values.len() < 2 {
        return;
    }
    let len = values.len().min(SPEED_HISTORY_WINDOW);
    let slice = &values[values.len() - len..];
    let denom = (SPEED_HISTORY_WINDOW - 1) as f32;
    let start_offset = SPEED_HISTORY_WINDOW - len;
    let mut pb = PathBuilder::stroke(px(1.75));
    for (i, &val) in slice.iter().enumerate() {
        let x = frame.bounds.origin.x + px(frame.width * ((start_offset + i) as f32 / denom));
        let y = series_point_y(frame, val, scale_max);
        if i == 0 {
            pb.move_to(point(x, y));
        } else {
            pb.line_to(point(x, y));
        }
    }
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
}

fn render_speed_plot(
    dl_pts: Vec<u64>,
    ul_pts: Vec<u64>,
    uploads: bool,
    scale_max: u64,
    t: &I18n,
    palette: RisukoPalette,
) -> Div {
    let dl_col = palette.detail_download;
    let ul_col = palette.primary;
    let grid_col = palette.border;
    let chart_canvas = div()
        .id("detail-speed-canvas")
        .w_full()
        .h(px(SPEED_CHART_HEIGHT))
        .flex_shrink_0()
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let frame = ChartFrame::compute(bounds, SPEED_CHART_BOTTOM_PAD);
                    frame.paint_grid(&[0.0, 0.5, 1.0], grid_col, window);
                    for idx in 0..=6 {
                        let x = frame.bounds.origin.x + px(frame.width * (idx as f32 / 6.0));
                        let mut vline = PathBuilder::stroke(px(1.)).dash_array(&[px(3.), px(3.)]);
                        vline.move_to(point(x, frame.plot_top));
                        vline.line_to(point(x, frame.plot_top + px(frame.plot_h)));
                        if let Ok(path) = vline.build() {
                            window.paint_path(path, grid_col);
                        }
                    }
                    if uploads {
                        paint_aligned_series(&frame, &ul_pts, scale_max, ul_col, window);
                    }
                    paint_aligned_series(&frame, &dl_pts, scale_max, dl_col, window);
                },
            )
            .size_full(),
        )
        .test_support();
    let y_axis = v_flex()
        .w(px(64.))
        .h(px(SPEED_CHART_HEIGHT))
        .flex_shrink_0()
        .justify_between()
        .items_end()
        .text_size(sp(10.))
        .font_features(tabular_nums())
        .text_color(palette.text_3)
        .child(div().text_size(sp(9.5)).child(t.t("task.task-speed-axis")))
        .child(format!("{}/s", bytes_to_size(scale_max)))
        .child(format!("{}/s", bytes_to_size(scale_max / 2)))
        .child("0 B/s");
    let x_axis = h_flex()
        .w_full()
        .justify_between()
        .text_size(sp(10.))
        .font_features(tabular_nums())
        .text_color(palette.text_3)
        .child(t.t_args(
            "task.task-speed-time-ago",
            &[("seconds", &SPEED_HISTORY_WINDOW.to_string())],
        ))
        .child(t.t("task.task-speed-time-axis"))
        .child(t.t("task.task-speed-now"));
    h_flex()
        .gap(gap::PEER)
        .items_start()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(gap::BOUND)
                .child(chart_canvas)
                .child(x_axis),
        )
        .child(y_axis)
}

fn render_speed_trend(model: &TaskDetailModel, t: &I18n, palette: RisukoPalette, cx: &App) -> Div {
    let task = &model.task;
    let dl_col = palette.detail_download;
    let ul_col = palette.primary;
    let uploads = task.uploads;
    let max_dl = model.download_history.iter().copied().max().unwrap_or(0);
    let max_ul = if uploads {
        model.upload_history.iter().copied().max().unwrap_or(0)
    } else {
        0
    };
    let scale_max = max_dl.max(max_ul).max(1);
    let dl_pts = model.download_history.clone();
    let ul_pts = if uploads {
        model.upload_history.clone()
    } else {
        Vec::new()
    };
    let title = if uploads {
        format!(
            "{} / {}",
            t.t("task.task-download-speed"),
            t.t("task.task-upload-speed")
        )
    } else {
        t.t("task.task-download-speed")
    };
    let dl_speed = if matches!(task.status, TaskStatus::Active { seeding: true }) {
        0
    } else {
        task.download_speed
    };
    let mut legend = h_flex()
        .flex_row_dir(cx)
        .items_center()
        .gap(gap::GROUP)
        .child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::BOUND)
                .text_size(sp(11.))
                .font_features(tabular_nums())
                .text_color(palette.text_2)
                .child(div().size(px(7.)).rounded_full().bg(dl_col))
                .child(format!("{}/s", bytes_to_size(dl_speed))),
        );
    if uploads {
        legend = legend.child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::BOUND)
                .text_size(sp(11.))
                .font_features(tabular_nums())
                .text_color(palette.text_2)
                .child(div().size(px(7.)).rounded_full().bg(ul_col))
                .child(format!("{}/s", bytes_to_size(task.upload_speed))),
        );
    }

    card_box(palette)
        .gap(gap::PEER)
        .child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .justify_between()
                .gap(gap::PEER)
                .child(
                    div()
                        .text_size(sp(12.))
                        .font_medium()
                        .text_color(palette.text_2)
                        .child(title),
                )
                .child(legend),
        )
        .child(render_speed_plot(
            dl_pts, ul_pts, uploads, scale_max, t, palette,
        ))
}

fn graphic_grid_dims(len: usize, outer_w: f32) -> (usize, usize) {
    let cols = ((((outer_w - 10.0) / 13.0).floor() as isize) + 1).max(1) as usize;
    let grid_cols = if len > 8 && len <= cols * 2 {
        len.div_ceil(2).min(cols)
    } else {
        len.min(cols).max(1)
    };
    let rows = if len > 0 { len.div_ceil(grid_cols) } else { 0 };
    (grid_cols, rows)
}

fn render_piece_graphic(
    model: &TaskDetailModel,
    inline_mode: bool,
    palette: RisukoPalette,
) -> Option<Div> {
    let task = &model.task;
    if !(task.is_bt || task.has_multi_chunk) || model.piece_grid.is_empty() {
        return None;
    }
    let cells: Vec<u8> = model.piece_grid.iter().copied().take(512).collect();
    let est_w = if inline_mode { 324.0 } else { 420.0 };
    let (_, rows) = graphic_grid_dims(cells.len(), est_w);
    let height = if rows > 0 {
        (rows - 1) as f32 * 13.0 + 10.0 + 8.0
    } else {
        18.0
    };
    let graphic_ramp = palette.graphic;
    let outline = palette.graphic_outline;
    let graphic = div().w_full().h(px(height)).child(
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let outer_w = f32::from(bounds.size.width).max(10.0);
                let (grid_cols, _) = graphic_grid_dims(cells.len(), outer_w);
                let total_w = 13.0 * (grid_cols.saturating_sub(1) as f32) + 10.0;
                let x_off = ((outer_w - total_w) / 2.0).max(0.0);
                let ox = f32::from(bounds.origin.x);
                let oy = f32::from(bounds.origin.y);
                for (i, &lvl) in cells.iter().enumerate() {
                    let x = ox + x_off + (i % grid_cols) as f32 * 13.0;
                    let y = oy + 4.0 + (i / grid_cols) as f32 * 13.0;
                    let rect = Bounds::new(point(px(x), px(y)), size(px(10.), px(10.)));
                    window.paint_quad(
                        fill(rect, graphic_ramp[(lvl as usize).min(4)])
                            .corner_radii(px(2.))
                            .border_color(outline)
                            .border_widths(px(1.)),
                    );
                }
            },
        )
        .size_full(),
    );
    Some(card_box(palette).bg(palette.graphic_bg).child(graphic))
}

fn render_split_bars(splits: &[(String, u8)], palette: RisukoPalette, cx: &App) -> Div {
    let mut wrap = v_flex().gap(gap::BOUND).pt(gap::BOUND);
    for pair in splits.chunks(2) {
        let mut row = h_flex().flex_row_dir(cx).gap(gap::GROUP);
        for (lbl, pct) in pair {
            let frac = f32::from(*pct) / 100.0;
            let fill_col = if *pct >= 75 {
                palette.graphic[4]
            } else if *pct >= 50 {
                palette.graphic[3]
            } else if *pct > 0 {
                palette.graphic[2]
            } else {
                palette.graphic[1]
            };
            row = row.child(
                h_flex()
                    .flex_row_dir(cx)
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(gap::BOUND)
                    .text_size(sp(10.5))
                    .font_features(tabular_nums())
                    .child(
                        div()
                            .w(px(22.))
                            .flex_shrink_0()
                            .text_color(palette.text_3)
                            .child(lbl.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row_dir(cx)
                            .flex_1()
                            .h(px(4.))
                            .rounded(px(2.))
                            .bg(palette.surface_2)
                            .overflow_hidden()
                            .child(div().h_full().w(relative(frac)).bg(fill_col)),
                    )
                    .child(
                        div()
                            .w(px(30.))
                            .flex_shrink_0()
                            .text_end(cx)
                            .text_color(palette.text_3)
                            .child(format!("{pct}%")),
                    ),
            );
        }
        if pair.len() == 1 {
            row = row.child(div().flex_1().min_w_0());
        }
        wrap = wrap.child(row);
    }
    wrap
}

fn render_progress_section(task: &TaskItem, t: &I18n, palette: RisukoPalette, cx: &App) -> Div {
    let is_active = matches!(task.status, TaskStatus::Active { .. });
    let is_seeder = matches!(task.status, TaskStatus::Active { seeding: true });
    let note = if matches!(task.status, TaskStatus::Checking { .. }) {
        Some((t.t("task.checking-files"), palette.text_2))
    } else if is_active
        && !is_seeder
        && task.download_speed > 0
        && task.total_length > task.completed_length
    {
        let txt = format_eta_localized(
            task.total_length - task.completed_length,
            task.download_speed,
            t,
        );
        (!txt.is_empty()).then(|| {
            let left = format!("{} {txt}", t.t("task.remaining-prefix"));
            (left, palette.text_3)
        })
    } else {
        None
    };
    let mut header = h_flex()
        .flex_row_dir(cx)
        .items_center()
        .justify_between()
        .gap(gap::PEER)
        .text_size(sp(12.))
        .font_features(tabular_nums())
        .child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::PEER)
                .child(
                    div()
                        .text_size(sp(20.))
                        .font_bold()
                        .text_color(palette.text_1)
                        .child(format_progress_percent(
                            task.total_length,
                            task.shown_length(),
                        )),
                )
                .child(
                    div()
                        .text_color(palette.text_2)
                        .child(if task.total_length > 0 {
                            format!(
                                "{} / {}",
                                bytes_to_size_precision(task.shown_length(), 2),
                                bytes_to_size_precision(task.total_length, 2)
                            )
                        } else {
                            bytes_to_size_precision(task.completed_length, 2)
                        }),
                ),
        );
    if let Some((note, color)) = note {
        header = header.child(div().text_color(color).child(note));
    }

    let mut box_el = card_box(palette)
        .gap(gap::PEER)
        .child(header)
        .child(progress_bar(
            task.progress(),
            task.status.bar_color(&palette),
            5.,
            palette,
            cx,
        ));
    if !task.split_progress.is_empty() {
        box_el = box_el.child(render_split_bars(&task.split_progress, palette, cx));
    }
    box_el
}

fn render_activity_stats(task: &TaskItem, t: &I18n, palette: RisukoPalette, cx: &App) -> Div {
    let is_seeder = matches!(task.status, TaskStatus::Active { seeding: true });
    let checking = matches!(task.status, TaskStatus::Checking { .. });
    let mut tiles = Vec::new();
    if !is_seeder && !checking {
        tiles.push((
            t.t("task.task-download-speed"),
            format!("{}/s", bytes_to_size(task.download_speed)),
        ));
    }
    if task.uploads && !checking {
        tiles.push((
            t.t("task.task-upload-speed"),
            format!("{}/s", bytes_to_size(task.upload_speed)),
        ));
    }
    tiles.push((t.t("task.task-connections"), task.connections.to_string()));
    if task.is_bt {
        tiles.push((t.t("task.task-num-seeders"), task.num_seeders.to_string()));
    }
    if task.uploads {
        tiles.push((
            t.t("task.task-upload-length"),
            bytes_to_size(task.upload_length),
        ));
        let ratio = if task.total_length > 0 {
            format!(
                "{:.2}",
                task.upload_length as f64 / task.total_length as f64
            )
        } else {
            "0.00".to_string()
        };
        tiles.push((t.t("task.task-ratio"), ratio));
    }
    let mut rows = v_flex().gap(gap::PEER);
    for pair in tiles.chunks(2) {
        let mut row = h_flex().flex_row_dir(cx).gap(gap::PEER);
        for (lbl, val) in pair {
            row = row.child(stat_tile(lbl.clone(), val.clone(), palette));
        }
        rows = rows.child(row);
    }
    rows
}

pub(super) fn render_activity(
    model: &TaskDetailModel,
    inline_mode: bool,
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let mut col = v_flex()
        .gap(gap::GROUP)
        .child(render_speed_trend(model, t, palette, cx));
    if let Some(graphic) = render_piece_graphic(model, inline_mode, palette) {
        col = col.child(graphic);
    }
    col.child(render_progress_section(&model.task, t, palette, cx))
        .child(render_activity_stats(&model.task, t, palette, cx))
}

#[cfg(test)]
mod tests {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        div, point, px, size, AppContext as _, Bounds, Context, IntoElement, Render,
        TestAppContext, Window, WindowBounds, WindowOptions,
    };
    use risuko_core::i18n::I18n;
    use serde_json::{json, Value};

    use super::*;
    use crate::ui::model::{TaskDetailModel, TaskItem};
    use crate::ui::theme::RisukoPalette;

    struct ActivityHarness {
        model: TaskDetailModel,
        i18n: I18n,
    }

    impl Render for ActivityHarness {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let palette = RisukoPalette::current(cx);
            div().w(px(620.)).p(px(16.)).child(render_activity(
                &self.model,
                false,
                &self.i18n,
                palette,
                cx,
            ))
        }
    }

    #[gpui_kit::test]
    fn speed_plot_canvas_preserves_explicit_height_and_width(cx: &mut TestAppContext) {
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.), px(0.)),
                size(px(640.), px(480.)),
            ))),
            ..Default::default()
        };
        let task = TaskItem::from_value(&json!({
            "gid": "g1",
            "status": "active",
            "totalLength": "5368709120",
            "completedLength": "14617149",
            "downloadSpeed": "7370000",
            "connections": "16",
            "files": [{ "path": "/dl/5GB.zip", "length": "5368709120", "completedLength": "14617149" }]
        }));
        let model = TaskDetailModel {
            task,
            peers: Vec::new(),
            options: Value::Null,
            download_history: vec![1_000_000, 3_500_000, 7_370_000],
            upload_history: Vec::new(),
            piece_grid: Vec::new(),
        };
        let (handle, _) = cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::open_window(opts, cx, |_, cx| {
                cx.new(|_| ActivityHarness {
                    model,
                    i18n: I18n::new("en-US"),
                })
            })
            .expect("open window")
        });

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let canvas_el = window
                .try_find("detail-speed-canvas")
                .expect("detail-speed-canvas must exist");
            let bounds = canvas_el.bounds();
            assert!(
                f32::from(bounds.size.width) >= 400.0,
                "canvas width collapsed: {:?}",
                bounds
            );
            assert!(
                (f32::from(bounds.size.height) - SPEED_CHART_HEIGHT).abs() <= 1.0,
                "canvas height collapsed: {:?}",
                bounds
            );
        })
        .expect("check speed plot bounds");
    }

    #[test]
    fn series_point_y_maps_speed_range_onto_plot_frame() {
        let bounds = Bounds::new(
            point(px(10.), px(20.)),
            size(px(480.), px(SPEED_CHART_HEIGHT)),
        );
        let frame = ChartFrame::compute(bounds, SPEED_CHART_BOTTOM_PAD);
        assert_eq!(f32::from(frame.plot_top), 24.0);
        assert_eq!(frame.plot_h, 96.0);
        assert_eq!(f32::from(series_point_y(&frame, 100, 100)), 24.0);
        assert_eq!(f32::from(series_point_y(&frame, 50, 100)), 72.0);
        assert_eq!(f32::from(series_point_y(&frame, 0, 100)), 120.0);
    }
}
