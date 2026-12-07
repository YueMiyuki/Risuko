use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    canvas, div, fill, point, px, quad, rgb, size, BorderStyle, Bounds, Context, Corners, Div,
    Edges, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::stats_timeline::{StatsPreset, StatsTimelineView};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use super::motion::{mo_enter, spinning_icon, EnterPreset};
use super::theme::RisukoPalette;
use super::toast;
use super::widgets::{
    card_box, chip_btn, page_header, pill_badge, segmented_tabs, status_banner, ChartFrame,
    IconBtn, SegTabItem,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpeedDir {
    Down,
    Up,
    Both,
}

impl SpeedDir {
    const ALL: [Self; 3] = [Self::Down, Self::Up, Self::Both];

    fn id(self) -> &'static str {
        match self {
            Self::Down => "stats-dir-Down",
            Self::Up => "stats-dir-Up",
            Self::Both => "stats-dir-Both",
        }
    }

    fn label_key(self) -> &'static str {
        match self {
            Self::Down => "stats.down",
            Self::Up => "stats.up",
            Self::Both => "stats.both",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Down => 0,
            Self::Up => 1,
            Self::Both => 2,
        }
    }
}

struct BarSlot {
    label: String,
    total: u64,
    segs: Vec<(Hsla, u64)>,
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
        s.reload_inner(false, window, cx);
        s
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_inner(false, window, cx);
    }

    fn reload_inner(
        &mut self,
        notify_on_success: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reload_seq = self.reload_seq.wrapping_add(1);
        let seq = self.reload_seq;
        self.loading = true;
        self.error = None;
        cx.notify();
        let preset = self.range;
        toast::spawn_core_result(
            &self.core,
            move |core| async move { core.get_stats_timeline(preset).await },
            window,
            cx,
            move |v, res, window, cx| {
                if v.reload_seq != seq {
                    return;
                }
                v.loading = false;
                match res {
                    Ok(data) => {
                        if let Some(ref flt) = v.protocol_filter {
                            if !data.protocol_totals.iter().any(|p| p.protocol == *flt) {
                                v.protocol_filter = None;
                            }
                        }
                        v.timeline = Some(data);
                        v.error = None;
                        if notify_on_success {
                            let msg = v.core.i18n().t("stats.refreshed");
                            toast::success(msg, window, cx);
                        }
                    }
                    Err(e) => {
                        toast::error(e.clone(), window, cx);
                        v.error = Some(e);
                    }
                }
                cx.notify();
            },
        );
    }

    fn render_header(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let rtl = t.is_rtl();
        let ranges = StatsPreset::ALL;
        let active_idx = ranges.iter().position(|&r| r == self.range).unwrap_or(2);
        let items: Vec<SegTabItem> = ranges
            .iter()
            .copied()
            .map(|r| {
                SegTabItem::new(
                    SharedString::from(format!("stats-range-{r:?}")),
                    t.t(r.i18n_key()),
                    cx.listener(move |this, _, window, cx| {
                        this.range = r;
                        this.reload_inner(true, window, cx);
                    }),
                )
            })
            .collect();
        let range_bar = div().w(px(268.)).child(segmented_tabs(
            "stats-range-pill",
            active_idx,
            items,
            rtl,
            palette,
            window,
            cx,
        ));

        let flt = self.protocol_filter.as_deref();
        let total_received: u64 = self
            .timeline
            .as_ref()
            .map(|d| {
                d.protocol_totals
                    .iter()
                    .filter(|p| flt.is_none_or(|f| f == p.protocol))
                    .map(|p| p.received_bytes)
                    .sum()
            })
            .unwrap_or(0);

        let badge = pill_badge(
            format!(
                "{}: {}",
                t.t("stats.received"),
                bytes_to_size(total_received)
            ),
            palette.text_2,
            palette.surface_2,
        )
        .into_any_element();

        let refresh_btn = if self.loading {
            h_flex()
                .id("stats-refresh")
                .w(px(26.))
                .h(px(26.))
                .items_center()
                .justify_center()
                .child(spinning_icon(
                    IconName::RefreshCw,
                    px(13.),
                    palette.text_2,
                    "stats-refresh-spin",
                    cx,
                ))
                .into_any_element()
        } else {
            IconBtn::new("stats-refresh", IconName::RefreshCw)
                .on_click(cx.listener(|this, _, window, cx| this.reload_inner(true, window, cx)))
                .render(palette)
        };

        let right = h_flex()
            .gap(px(6.))
            .items_center()
            .child(range_bar)
            .child(refresh_btn)
            .into_any_element();

        page_header(
            "stats-page-title",
            t.t("app.nav-stats"),
            Some(badge),
            Some(right),
            window.viewport_size().width,
            palette,
        )
    }

    fn render_legend(
        &self,
        data: &StatsTimelineView,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut legend = h_flex().gap(px(8.)).flex_wrap().child(chip_btn(
            "stats-proto-all",
            t.t("stats.overall"),
            self.protocol_filter.is_none(),
            false,
            palette,
            cx.listener(|this, _, _, cx| {
                this.protocol_filter = None;
                cx.notify();
            }),
        ));
        for p in &data.protocol_totals {
            let name = p.protocol.clone();
            let active = self.protocol_filter.as_deref() == Some(name.as_str());
            legend = legend.child(
                h_flex()
                    .id(SharedString::from(format!("stats-proto-{name}")))
                    .h(px(26.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .items_center()
                    .gap(px(5.))
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .border_1()
                    .when(active, |el| {
                        el.bg(palette.primary_soft)
                            .border_color(palette.primary_selected_border)
                            .text_color(palette.primary)
                            .font_medium()
                    })
                    .when(!active, |el| {
                        el.bg(palette.surface_1)
                            .border_color(palette.border)
                            .text_color(palette.text_2)
                            .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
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
        legend
    }

    fn render_speed_chart(
        &self,
        data: &StatsTimelineView,
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let (labels, dl_vals, ul_vals) =
            collect_speed_series(data, self.protocol_filter.as_deref());
        let dir_mode = self.speed_dir;
        let raw_max = dl_vals
            .iter()
            .zip(ul_vals.iter())
            .map(|(&d, &u)| match dir_mode {
                SpeedDir::Down => d,
                SpeedDir::Up => u,
                SpeedDir::Both => d.max(u),
            })
            .max()
            .unwrap_or(0);
        let scale_max = raw_max.max(1024);
        let dl_col: Hsla = rgb(0x14b8a6).into();
        let ul_col: Hsla = rgb(0xfb923c).into();
        let dir_items: Vec<SegTabItem> = SpeedDir::ALL
            .iter()
            .copied()
            .map(|d| {
                SegTabItem::new(
                    d.id(),
                    t.t(d.label_key()),
                    cx.listener(move |this, _, _, cx| {
                        this.speed_dir = d;
                        cx.notify();
                    }),
                )
            })
            .collect();
        let dir_bar = div().w(px(164.)).child(segmented_tabs(
            "stats-dir-pill",
            dir_mode.index(),
            dir_items,
            t.is_rtl(),
            palette,
            window,
            cx,
        ));

        card_box(palette)
            .p(px(16.))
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
                                    .child(format!("{}/s", bytes_to_size(raw_max))),
                            ),
                    )
                    .child(dir_bar),
            )
            .child(
                div().w_full().h(px(250.)).child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, cx| {
                            let frame = ChartFrame::compute(bounds, 26.0);
                            frame.paint_grid(&[0.0, 0.25, 0.5, 0.75, 1.0], palette.border, window);
                            if labels.len() < 2 {
                                return;
                            }
                            if matches!(dir_mode, SpeedDir::Down | SpeedDir::Both) {
                                frame.paint_polyline(&dl_vals, scale_max, dl_col, false, window);
                            }
                            if matches!(dir_mode, SpeedDir::Up | SpeedDir::Both) {
                                frame.paint_polyline(&ul_vals, scale_max, ul_col, true, window);
                            }
                            let denom = (labels.len() - 1) as f32;
                            let centers: Vec<f32> = (0..labels.len())
                                .map(|i| frame.width * (i as f32 / denom))
                                .collect();
                            frame.paint_x_axis(&centers, &labels, palette.text_3, window, cx);
                        },
                    )
                    .size_full(),
                ),
            )
    }
}

fn collect_speed_series(
    data: &StatsTimelineView,
    proto_flt: Option<&str>,
) -> (Vec<String>, Vec<u64>, Vec<u64>) {
    let mut labels = Vec::with_capacity(data.speed_slots.len());
    let mut dl_vals = Vec::with_capacity(data.speed_slots.len());
    let mut ul_vals = Vec::with_capacity(data.speed_slots.len());
    for slot in &data.speed_slots {
        let (dl, ul) = match proto_flt {
            Some(flt) => slot.protocols.iter().filter(|p| p.protocol == flt).fold(
                (0u64, 0u64),
                |(d, u), p| {
                    (
                        d.saturating_add(p.download_speed),
                        u.saturating_add(p.upload_speed),
                    )
                },
            ),
            None => (slot.download_speed, slot.upload_speed),
        };
        labels.push(slot.label.clone());
        dl_vals.push(dl);
        ul_vals.push(ul);
    }
    (labels, dl_vals, ul_vals)
}

impl Render for StatsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let header = self.render_header(&t, palette, window, cx);

        let mut body_inner = v_flex()
            .w_full()
            .max_w(px(880.))
            .mx_auto()
            .px(px(36.))
            .py(px(20.))
            .gap(px(24.));

        if let Some(err) = &self.error {
            body_inner = body_inner.child(status_banner(err.clone(), true, palette));
        }

        if let Some(data) = &self.timeline {
            let flt = self.protocol_filter.as_deref();
            body_inner = body_inner
                .child(self.render_legend(data, &t, palette, cx))
                .child(render_volume_chart(data, flt, &t, palette))
                .when_some(
                    render_breakdown_table(data, flt, &t, palette),
                    |col, tbl| col.child(tbl),
                )
                .child(self.render_speed_chart(data, &t, palette, window, cx));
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

fn render_volume_chart(
    data: &StatsTimelineView,
    proto_flt: Option<&str>,
    t: &I18n,
    palette: RisukoPalette,
) -> Div {
    let slots: Vec<BarSlot> = data
        .buckets
        .iter()
        .map(|b| {
            let segs: Vec<(Hsla, u64)> = b
                .protocols
                .iter()
                .filter(|p| p.received_bytes > 0 && proto_flt.is_none_or(|f| f == p.protocol))
                .map(|p| (protocol_color(&p.protocol), p.received_bytes))
                .collect();
            let total = segs.iter().map(|&(_, bytes)| bytes).sum();
            BarSlot {
                label: b.label.clone(),
                total,
                segs,
            }
        })
        .collect();
    let max_bytes = slots.iter().map(|b| b.total).max().unwrap_or(0);
    let scale_max = max_bytes.max(1);
    let grid_col = palette.border;
    let label_col = palette.text_3;

    card_box(palette)
        .p(px(16.))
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
                        .child(bytes_to_size(max_bytes)),
                ),
        )
        .child(
            div().w_full().h(px(210.)).child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        let frame = ChartFrame::compute(bounds, 26.0);
                        frame.paint_grid(&[0.0, 0.25, 0.5, 0.75, 1.0], grid_col, window);
                        if slots.is_empty() {
                            return;
                        }
                        let slot_w = frame.width / slots.len() as f32;
                        let bar_w = (slot_w * 0.62).clamp(4.0, 38.0);
                        let mut centers = Vec::with_capacity(slots.len());
                        let mut labels = Vec::with_capacity(slots.len());
                        for (i, slot) in slots.iter().enumerate() {
                            let center = (i as f32 + 0.5) * slot_w;
                            let bar_x = bounds.origin.x + px(center - bar_w * 0.5);
                            paint_bar_slot(&frame, slot, bar_x, bar_w, scale_max, palette, window);
                            centers.push(center);
                            labels.push(slot.label.clone());
                        }
                        frame.paint_x_axis(&centers, &labels, label_col, window, cx);
                    },
                )
                .size_full(),
            ),
        )
}

fn paint_bar_slot(
    frame: &ChartFrame,
    slot: &BarSlot,
    bar_x: gpui_kit::Pixels,
    bar_w: f32,
    scale_max: u64,
    palette: RisukoPalette,
    window: &mut Window,
) {
    let radius = (bar_w * 0.25).clamp(2.0, 5.0);
    window.paint_quad(quad(
        Bounds::new(
            point(bar_x, frame.plot_top),
            size(px(bar_w), px(frame.plot_h)),
        ),
        Corners::all(px(radius)),
        palette.surface_2.opacity(0.75),
        Edges::all(px(1.)),
        palette.border,
        BorderStyle::Solid,
    ));
    if slot.total == 0 {
        return;
    }
    let fill_h = ((slot.total as f32 / scale_max as f32).clamp(0.0, 1.0) * frame.plot_h)
        .clamp(4.0, frame.plot_h);
    let mut cursor_y = frame.plot_top_off + frame.plot_h;
    let top_limit = cursor_y - fill_h;
    let count = slot.segs.len();
    for (idx, &(col, bytes)) in slot.segs.iter().enumerate() {
        let seg_h = if idx + 1 == count {
            (cursor_y - top_limit).max(0.0)
        } else {
            (fill_h * (bytes as f32 / slot.total as f32)).max(1.0)
        };
        let top_y = (cursor_y - seg_h).max(top_limit);
        let draw_h = (cursor_y - top_y).max(0.0);
        if draw_h <= 0.0 {
            continue;
        }
        let corners = segment_corners(idx, count, radius);
        window.paint_quad(
            fill(
                Bounds::new(
                    point(bar_x, frame.bounds.origin.y + px(top_y)),
                    size(px(bar_w), px(draw_h)),
                ),
                col,
            )
            .corner_radii(corners),
        );
        cursor_y = top_y;
    }
}

fn segment_corners(idx: usize, count: usize, radius: f32) -> Corners<gpui_kit::Pixels> {
    if count == 1 {
        Corners::all(px(radius))
    } else if idx == 0 {
        Corners {
            top_left: px(0.),
            top_right: px(0.),
            bottom_left: px(radius),
            bottom_right: px(radius),
        }
    } else if idx + 1 == count {
        Corners {
            top_left: px(radius),
            top_right: px(radius),
            bottom_left: px(0.),
            bottom_right: px(0.),
        }
    } else {
        Corners::all(px(0.))
    }
}

fn render_breakdown_table(
    data: &StatsTimelineView,
    proto_flt: Option<&str>,
    t: &I18n,
    palette: RisukoPalette,
) -> Option<Div> {
    let period_header = match data.preset {
        StatsPreset::Day => t.t("stats.time"),
        StatsPreset::Week | StatsPreset::Month => t.t("stats.period"),
        StatsPreset::SixMonths | StatsPreset::Year => t.t("stats.month"),
    };
    let mut rows = Vec::new();
    for bucket in data.buckets.iter().rev() {
        for bp in &bucket.protocols {
            if bp.received_bytes > 0 && proto_flt.is_none_or(|f| f == bp.protocol) {
                rows.push((&bucket.key, &bp.protocol, bp.received_bytes));
            }
        }
    }
    if rows.is_empty() {
        return None;
    }
    let mut table = v_flex()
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
                .child(div().w(px(140.)).child(period_header))
                .child(div().flex_1().child(t.t("stats.protocol")))
                .child(div().w(px(110.)).child(t.t("stats.received"))),
        );
    for (key, protocol, bytes) in rows {
        table = table.child(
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
                        .child(key.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .text_color(palette.text_1)
                        .child(protocol.clone()),
                )
                .child(
                    div()
                        .w(px(110.))
                        .text_color(palette.text_2)
                        .child(bytes_to_size(bytes)),
                ),
        );
    }
    Some(table)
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
