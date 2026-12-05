use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    canvas, div, fill, point, px, quad, rgb, size, BorderStyle, Bounds, Context, Corners, Edges,
    Hsla, InteractiveElement as _, IntoElement, ParentElement as _, PathBuilder, Pixels, Render,
    ShapedLine, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    TextAlign, TextRun, Window,
};
use risuko_core::stats_timeline::{select_axis_labels, StatsPreset, StatsTimelineView};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use super::motion::{mo_enter, segmented_pill_overlay, spinning_icon, EnterPreset};
use super::run_on_core;
use super::theme::RisukoPalette;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpeedDir {
    Down,
    Up,
    Both,
}

fn protocol_color(proto: &str) -> Hsla {
    match proto.to_ascii_lowercase().as_str() {
        "http" | "https" => rgb(0x619eff).into(),
        "bt" | "bittorrent" | "torrent" => rgb(0xa78bfa).into(),
        "ed2k" => rgb(0xf59e0b).into(),
        "ftp" | "sftp" => rgb(0x14b8a6).into(),
        "usenet" | "nzb" => rgb(0xec4899).into(),
        "media" | "hls" | "m3u8" => rgb(0x22c55e).into(),
        _ => rgb(0x94a3b8).into(),
    }
}

struct BarSlot {
    label: String,
    total: u64,
    segs: Vec<(Hsla, u64)>,
}

fn shape_axis_label(text: &str, font_size: Pixels, color: Hsla, window: &mut Window) -> ShapedLine {
    let s = SharedString::from(text.to_string());
    let run = TextRun {
        len: s.len(),
        font: window.text_style().font(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(s, font_size, &[run], None)
}

pub struct StatsView {
    core: Arc<RisukoCore>,
    range: StatsPreset,
    speed_dir: SpeedDir,
    protocol_filter: Option<String>,
    timeline: Option<StatsTimelineView>,
    error: Option<String>,
    loading: bool,
    reload_seq: u64,
}

impl StatsView {
    pub fn new(core: Arc<RisukoCore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut s = Self {
            core,
            range: StatsPreset::Month,
            speed_dir: SpeedDir::Both,
            protocol_filter: None,
            timeline: None,
            error: None,
            loading: false,
            reload_seq: 0,
        };
        s.reload(window, cx);
        s
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_seq = self.reload_seq.wrapping_add(1);
        let seq = self.reload_seq;
        self.loading = true;
        self.error = None;
        cx.notify();
        let preset = self.range;
        let rx = run_on_core(&self.core, move |core| async move {
            core.get_stats_timeline(preset).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update(cx, |v, cx| {
                if v.reload_seq != seq {
                    return;
                }
                match res {
                    Ok(Ok(data)) => {
                        if let Some(ref flt) = v.protocol_filter {
                            if !data.protocol_totals.iter().any(|p| p.protocol == *flt) {
                                v.protocol_filter = None;
                            }
                        }
                        v.timeline = Some(data);
                        v.error = None;
                    }
                    Ok(Err(e)) => {
                        v.error = Some(e);
                    }
                    Err(_) => {}
                }
                v.loading = false;
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for StatsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let rtl = t.is_rtl();

        let ranges = StatsPreset::ALL;
        let active_range_idx = ranges.iter().position(|&r| r == self.range).unwrap_or(2);
        let mut range_inner = h_flex().relative().h(px(24.)).child(
            segmented_pill_overlay(
                "stats-range-pill",
                active_range_idx,
                ranges.len(),
                rtl,
                palette.bg,
                px(5.),
                window,
                cx,
            )
            .shadow_xs(),
        );
        for r in ranges {
            let active = self.range == r;
            range_inner = range_inner.child(
                h_flex()
                    .id(SharedString::from(format!("stats-range-{r:?}")))
                    .relative()
                    .w(px(52.))
                    .h_full()
                    .rounded(px(5.))
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .font_medium()
                    .when(active, |el| el.text_color(palette.text_1))
                    .when(!active, |el| {
                        el.text_color(palette.text_2)
                            .hover(|s| s.text_color(palette.text_1))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.range = r;
                        this.reload(window, cx);
                    }))
                    .child(t.t(r.i18n_key())),
            );
        }
        let range_bar = h_flex()
            .p(px(2.))
            .rounded(px(7.))
            .bg(palette.surface_2)
            .child(range_inner);

        let proto_flt_owned = self.protocol_filter.clone();
        let total_received: u64 = self
            .timeline
            .as_ref()
            .map(|d| {
                d.protocol_totals
                    .iter()
                    .filter(|p| proto_flt_owned.as_deref().is_none_or(|f| f == p.protocol))
                    .map(|p| p.received_bytes)
                    .sum()
            })
            .unwrap_or(0);

        #[cfg(not(target_os = "macos"))]
        let header_pr = px(128.);
        #[cfg(target_os = "macos")]
        let header_pr = px(0.);

        let header = h_flex()
            .mx(px(36.))
            .pt(px(8.))
            .pb(px(8.))
            .pr(header_pr)
            .border_b_1()
            .border_color(palette.border)
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child(t.t("app.nav-stats")),
                    )
                    .child(
                        div()
                            .px(px(8.))
                            .py(px(2.))
                            .rounded(px(6.))
                            .bg(palette.surface_2)
                            .text_size(px(11.5))
                            .text_color(palette.text_2)
                            .child(format!(
                                "{}: {}",
                                t.t("stats.received"),
                                bytes_to_size(total_received)
                            )),
                    ),
            )
            .child(
                h_flex().gap(px(6.)).items_center().child(range_bar).child(
                    h_flex()
                        .id("stats-refresh")
                        .w(px(26.))
                        .h(px(26.))
                        .rounded(px(6.))
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_color(palette.text_2)
                        .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.reload(window, cx);
                        }))
                        .child(if self.loading {
                            spinning_icon(
                                IconName::RefreshCw,
                                px(13.),
                                palette.text_2,
                                "stats-refresh-spin",
                                cx,
                            )
                        } else {
                            Icon::new(IconName::RefreshCw)
                                .size(px(13.))
                                .into_any_element()
                        }),
                ),
            );

        let mut body_inner = v_flex()
            .w_full()
            .max_w(px(880.))
            .mx_auto()
            .px(px(36.))
            .py(px(20.))
            .gap(px(24.));

        if let Some(err) = &self.error {
            body_inner = body_inner.child(
                div()
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(6.))
                    .bg(palette.danger.opacity(0.10))
                    .border_1()
                    .border_color(palette.danger.opacity(0.35))
                    .text_size(px(12.))
                    .text_color(palette.danger)
                    .child(err.clone()),
            );
        }

        if let Some(data) = &self.timeline {
            let proto_flt = self.protocol_filter.as_deref();

            let mut legend = h_flex().gap(px(10.)).flex_wrap();
            let all_active = self.protocol_filter.is_none();
            legend = legend.child(
                h_flex()
                    .id("stats-proto-all")
                    .h(px(24.))
                    .px(px(8.))
                    .rounded(px(6.))
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(11.))
                    .bg(if all_active {
                        palette.primary_soft
                    } else {
                        palette.surface_2
                    })
                    .text_color(if all_active {
                        palette.primary
                    } else {
                        palette.text_2
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.protocol_filter = None;
                        cx.notify();
                    }))
                    .child(t.t("stats.overall")),
            );
            for p in &data.protocol_totals {
                let name = p.protocol.clone();
                let active = self.protocol_filter.as_deref() == Some(name.as_str());
                legend = legend.child(
                    h_flex()
                        .id(SharedString::from(format!("stats-proto-{name}")))
                        .h(px(24.))
                        .px(px(8.))
                        .rounded(px(6.))
                        .items_center()
                        .gap(px(5.))
                        .cursor_pointer()
                        .text_size(px(11.))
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
                            this.protocol_filter = Some(name.clone());
                            cx.notify();
                        }))
                        .child(
                            div()
                                .w(px(7.))
                                .h(px(7.))
                                .rounded_full()
                                .bg(protocol_color(&p.protocol)),
                        )
                        .child(format!(
                            "{} ({})",
                            p.protocol,
                            bytes_to_size(p.received_bytes)
                        )),
                );
            }

            let bar_slots: Vec<BarSlot> = data
                .buckets
                .iter()
                .map(|b| {
                    let segs: Vec<(Hsla, u64)> = b
                        .protocols
                        .iter()
                        .filter(|p| {
                            p.received_bytes > 0 && proto_flt.is_none_or(|f| f == p.protocol)
                        })
                        .map(|p| (protocol_color(&p.protocol), p.received_bytes))
                        .collect();
                    let total: u64 = segs.iter().map(|&(_, bytes)| bytes).sum();
                    BarSlot {
                        label: b.label.clone(),
                        total,
                        segs,
                    }
                })
                .collect();

            let max_bar_bytes = bar_slots.iter().map(|b| b.total).max().unwrap_or(0);
            let scale_max_bytes = max_bar_bytes.max(1);
            let grid_col = palette.border;
            let label_col = palette.text_3;
            let empty_bar_bg = palette.surface_2.opacity(0.75);
            let empty_bar_border = palette.border;

            let volume_chart = v_flex()
                .p(px(16.))
                .rounded(px(8.))
                .bg(palette.surface_1)
                .border_1()
                .border_color(palette.border)
                .gap(px(10.))
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_semibold()
                                .text_color(palette.text_1)
                                .child(t.t("stats.volume-chart-label")),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.text_3)
                                .child(bytes_to_size(max_bar_bytes)),
                        ),
                )
                .child(
                    div().w_full().h(px(210.)).child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, cx| {
                                let w = f32::from(bounds.size.width).max(1.0);
                                let h = f32::from(bounds.size.height).max(1.0);
                                let plot_top_off = 4.0f32;
                                let label_strip_h = 26.0f32;
                                let plot_h = (h - plot_top_off - label_strip_h).max(1.0);
                                let plot_top = bounds.origin.y + px(plot_top_off);

                                for step in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
                                    let y = plot_top + px(plot_h * step);
                                    let mut grid =
                                        PathBuilder::stroke(px(1.)).dash_array(&[px(4.), px(3.)]);
                                    grid.move_to(point(bounds.origin.x, y));
                                    grid.line_to(point(bounds.origin.x + px(w), y));
                                    if let Ok(path) = grid.build() {
                                        window.paint_path(path, grid_col);
                                    }
                                }

                                let n = bar_slots.len();
                                if n == 0 {
                                    return;
                                }

                                let slot_w = w / n as f32;
                                let bar_w = (slot_w * 0.62).clamp(4.0, 38.0);
                                let radius = (bar_w * 0.25).clamp(2.0, 5.0);
                                let mut centers = Vec::with_capacity(n);
                                let mut widths = Vec::with_capacity(n);
                                let mut shaped = Vec::with_capacity(n);
                                let mut label_refs: Vec<&str> = Vec::with_capacity(n);

                                for (i, slot) in bar_slots.iter().enumerate() {
                                    let label = &slot.label;
                                    let total = &slot.total;
                                    let segs = &slot.segs;
                                    let center = (i as f32 + 0.5) * slot_w;
                                    let bar_left = center - bar_w * 0.5;
                                    let bar_x = bounds.origin.x + px(bar_left);

                                    window.paint_quad(quad(
                                        Bounds::new(
                                            point(bar_x, plot_top),
                                            size(px(bar_w), px(plot_h)),
                                        ),
                                        Corners::all(px(radius)),
                                        empty_bar_bg,
                                        Edges::all(px(1.)),
                                        empty_bar_border,
                                        BorderStyle::Solid,
                                    ));

                                    if *total > 0 {
                                        let fill_h = ((*total as f32 / scale_max_bytes as f32)
                                            .clamp(0.0, 1.0)
                                            * plot_h)
                                            .max(4.0)
                                            .min(plot_h);
                                        let mut cursor_y = plot_top_off + plot_h;
                                        let seg_count = segs.len();
                                        for (seg_idx, &(col, bytes)) in segs.iter().enumerate() {
                                            let seg_h = if seg_idx + 1 == seg_count {
                                                (cursor_y - (plot_top_off + plot_h - fill_h))
                                                    .max(0.0)
                                            } else {
                                                (fill_h * (bytes as f32 / *total as f32)).max(1.0)
                                            };
                                            let top_y = (cursor_y - seg_h)
                                                .max(plot_top_off + plot_h - fill_h);
                                            let draw_h = (cursor_y - top_y).max(0.0);
                                            if draw_h > 0.0 {
                                                let corners = if seg_count == 1 {
                                                    Corners::all(px(radius))
                                                } else if seg_idx == 0 {
                                                    Corners {
                                                        top_left: px(0.),
                                                        top_right: px(0.),
                                                        bottom_left: px(radius),
                                                        bottom_right: px(radius),
                                                    }
                                                } else if seg_idx + 1 == seg_count {
                                                    Corners {
                                                        top_left: px(radius),
                                                        top_right: px(radius),
                                                        bottom_left: px(0.),
                                                        bottom_right: px(0.),
                                                    }
                                                } else {
                                                    Corners::all(px(0.))
                                                };
                                                window.paint_quad(
                                                    fill(
                                                        Bounds::new(
                                                            point(
                                                                bar_x,
                                                                bounds.origin.y + px(top_y),
                                                            ),
                                                            size(px(bar_w), px(draw_h)),
                                                        ),
                                                        col,
                                                    )
                                                    .corner_radii(corners),
                                                );
                                                cursor_y = top_y;
                                            }
                                        }
                                    }

                                    let line = shape_axis_label(label, px(10.5), label_col, window);
                                    centers.push(center);
                                    widths.push(f32::from(line.width));
                                    shaped.push(line);
                                    label_refs.push(label.as_str());
                                }

                                let visible =
                                    select_axis_labels(&centers, &widths, &label_refs, w, 8.0);
                                let label_y = plot_top + px(plot_h + 7.0);
                                for (idx, left) in visible {
                                    let _ = shaped[idx].paint(
                                        point(bounds.origin.x + px(left), label_y),
                                        px(14.),
                                        TextAlign::Left,
                                        None,
                                        window,
                                        cx,
                                    );
                                }
                            },
                        )
                        .size_full(),
                    ),
                );

            let period_col_header = match data.preset {
                StatsPreset::Day => t.t("stats.time"),
                StatsPreset::Week | StatsPreset::Month => t.t("stats.period"),
                StatsPreset::SixMonths | StatsPreset::Year => t.t("stats.month"),
            };

            let mut table_row_count = 0usize;
            let mut breakdown_table = v_flex()
                .rounded(px(8.))
                .border_1()
                .border_color(palette.border)
                .overflow_hidden()
                .child(
                    h_flex()
                        .px(px(12.))
                        .py(px(7.))
                        .bg(palette.surface_1)
                        .border_b_1()
                        .border_color(palette.border)
                        .text_size(px(11.))
                        .font_medium()
                        .text_color(palette.text_3)
                        .child(div().w(px(140.)).child(period_col_header))
                        .child(div().flex_1().child(t.t("stats.protocol")))
                        .child(div().w(px(110.)).child(t.t("stats.received"))),
                );

            for bucket in data.buckets.iter().rev() {
                for bp in &bucket.protocols {
                    if bp.received_bytes == 0 || proto_flt.is_some_and(|f| f != bp.protocol) {
                        continue;
                    }
                    table_row_count += 1;
                    breakdown_table = breakdown_table.child(
                        h_flex()
                            .px(px(12.))
                            .py(px(6.))
                            .border_b_1()
                            .border_color(palette.border)
                            .text_size(px(12.))
                            .child(
                                div()
                                    .w(px(140.))
                                    .text_color(palette.text_2)
                                    .child(bucket.key.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_color(palette.text_1)
                                    .child(bp.protocol.clone()),
                            )
                            .child(
                                div()
                                    .w(px(110.))
                                    .text_color(palette.text_2)
                                    .child(bytes_to_size(bp.received_bytes)),
                            ),
                    );
                }
            }

            let speed_points: Vec<(String, f64, f64)> = data
                .speed_slots
                .iter()
                .map(|slot| {
                    if let Some(flt) = proto_flt {
                        let (dl, ul) = slot.protocols.iter().filter(|p| p.protocol == flt).fold(
                            (0u64, 0u64),
                            |(d, u), p| {
                                (
                                    d.saturating_add(p.download_speed),
                                    u.saturating_add(p.upload_speed),
                                )
                            },
                        );
                        (slot.label.clone(), dl as f64, ul as f64)
                    } else {
                        (
                            slot.label.clone(),
                            slot.download_speed as f64,
                            slot.upload_speed as f64,
                        )
                    }
                })
                .collect();
            let dir_mode = self.speed_dir;
            let raw_max_s = speed_points
                .iter()
                .map(|p| match dir_mode {
                    SpeedDir::Down => p.1,
                    SpeedDir::Up => p.2,
                    SpeedDir::Both => p.1.max(p.2),
                })
                .fold(0.0_f64, f64::max);
            let scale_max_s = raw_max_s.max(1024.0);
            let dl_col: Hsla = rgb(0x14b8a6).into();
            let ul_col: Hsla = rgb(0xfb923c).into();

            let dir_tabs = [
                (SpeedDir::Down, t.t("stats.down")),
                (SpeedDir::Up, t.t("stats.up")),
                (SpeedDir::Both, t.t("stats.both")),
            ];
            let mut dir_bar = h_flex()
                .p(px(2.))
                .rounded(px(6.))
                .bg(palette.surface_2)
                .gap(px(2.));
            for (d, lbl) in dir_tabs {
                let active = self.speed_dir == d;
                dir_bar = dir_bar.child(
                    h_flex()
                        .id(SharedString::from(format!("stats-dir-{d:?}")))
                        .h(px(24.))
                        .px(px(9.))
                        .rounded(px(5.))
                        .items_center()
                        .cursor_pointer()
                        .text_size(px(11.))
                        .when(active, |el| {
                            el.bg(palette.bg).shadow_xs().text_color(palette.text_1)
                        })
                        .when(!active, |el| el.text_color(palette.text_2))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.speed_dir = d;
                            cx.notify();
                        }))
                        .child(lbl),
                );
            }

            let speed_chart = v_flex()
                .p(px(16.))
                .rounded(px(8.))
                .bg(palette.surface_1)
                .border_1()
                .border_color(palette.border)
                .gap(px(10.))
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_semibold()
                                        .text_color(palette.text_1)
                                        .child(t.t("stats.speed")),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(palette.text_3)
                                        .child(format!("{}/s", bytes_to_size(raw_max_s as u64))),
                                ),
                        )
                        .child(dir_bar),
                )
                .child(
                    div().w_full().h(px(250.)).child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, cx| {
                                let w = f32::from(bounds.size.width).max(1.0);
                                let h = f32::from(bounds.size.height).max(1.0);
                                let plot_top_off = 4.0f32;
                                let label_strip_h = 26.0f32;
                                let plot_h = (h - plot_top_off - label_strip_h).max(1.0);
                                let plot_top = bounds.origin.y + px(plot_top_off);

                                for step in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
                                    let y = plot_top + px(plot_h * step);
                                    let mut grid =
                                        PathBuilder::stroke(px(1.)).dash_array(&[px(4.), px(3.)]);
                                    grid.move_to(point(bounds.origin.x, y));
                                    grid.line_to(point(bounds.origin.x + px(w), y));
                                    if let Ok(path) = grid.build() {
                                        window.paint_path(path, grid_col);
                                    }
                                }

                                let n = speed_points.len();
                                if n < 2 {
                                    return;
                                }
                                let denom = (n - 1) as f32;

                                if matches!(dir_mode, SpeedDir::Down | SpeedDir::Both) {
                                    let mut pb = PathBuilder::stroke(px(2.));
                                    for (i, (_, dl, _)) in speed_points.iter().enumerate() {
                                        let x = bounds.origin.x + px(w * (i as f32 / denom));
                                        let norm = (*dl / scale_max_s).clamp(0.0, 1.0) as f32;
                                        let y = plot_top + px(plot_h - norm * (plot_h - 6.0) - 3.0);
                                        if i == 0 {
                                            pb.move_to(point(x, y));
                                        } else {
                                            pb.line_to(point(x, y));
                                        }
                                    }
                                    if let Ok(path) = pb.build() {
                                        window.paint_path(path, dl_col);
                                    }
                                }

                                if matches!(dir_mode, SpeedDir::Up | SpeedDir::Both) {
                                    let mut pb =
                                        PathBuilder::stroke(px(1.75)).dash_array(&[px(5.), px(3.)]);
                                    for (i, (_, _, ul)) in speed_points.iter().enumerate() {
                                        let x = bounds.origin.x + px(w * (i as f32 / denom));
                                        let norm = (*ul / scale_max_s).clamp(0.0, 1.0) as f32;
                                        let y = plot_top + px(plot_h - norm * (plot_h - 6.0) - 3.0);
                                        if i == 0 {
                                            pb.move_to(point(x, y));
                                        } else {
                                            pb.line_to(point(x, y));
                                        }
                                    }
                                    if let Ok(path) = pb.build() {
                                        window.paint_path(path, ul_col);
                                    }
                                }

                                let mut centers = Vec::with_capacity(n);
                                let mut widths = Vec::with_capacity(n);
                                let mut shaped = Vec::with_capacity(n);
                                let mut label_refs: Vec<&str> = Vec::with_capacity(n);
                                for (i, (label, _, _)) in speed_points.iter().enumerate() {
                                    let line = shape_axis_label(label, px(10.5), label_col, window);
                                    centers.push(w * (i as f32 / denom));
                                    widths.push(f32::from(line.width));
                                    shaped.push(line);
                                    label_refs.push(label.as_str());
                                }
                                let visible =
                                    select_axis_labels(&centers, &widths, &label_refs, w, 10.0);
                                let label_y = plot_top + px(plot_h + 7.0);
                                for (idx, left) in visible {
                                    let _ = shaped[idx].paint(
                                        point(bounds.origin.x + px(left), label_y),
                                        px(14.),
                                        TextAlign::Left,
                                        None,
                                        window,
                                        cx,
                                    );
                                }
                            },
                        )
                        .size_full(),
                    ),
                );

            body_inner = body_inner
                .child(legend)
                .child(volume_chart)
                .when(table_row_count > 0, |col| col.child(breakdown_table))
                .child(speed_chart);
        } else if self.loading {
            body_inner = body_inner.child(
                div()
                    .py(px(48.))
                    .text_size(px(13.))
                    .text_color(palette.text_3)
                    .child(t.t("stats.loading")),
            );
        }

        v_flex()
            .id("stats-view")
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(palette.bg)
            .child(header)
            .child(mo_enter(
                v_flex()
                    .id("stats-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .child(body_inner),
                SharedString::from(format!(
                    "stats-body-{:?}-{}",
                    self.range,
                    self.protocol_filter.as_deref().unwrap_or("all")
                )),
                EnterPreset::TabEnter,
                cx,
            ))
            .test_support()
    }
}
