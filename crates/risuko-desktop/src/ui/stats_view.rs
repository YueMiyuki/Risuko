use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    canvas, div, fill, hsla, point, px, relative, rgb, size, App, AppContext as _, Bounds, Context,
    Div, Entity, Hsla, InteractiveElement as _, IntoElement, MouseMoveEvent, ParentElement as _,
    PathBuilder, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, TextRun, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::downsample::{bucket_by_time as downsample_by_time, TimeBucket};
use risuko_core::utils::format::{bytes_to_size, epoch_to_year_month, format_short_date_time};
use risuko_core::RisukoCore;
use risuko_engine::engine::stats::{
    DownloadStatsQuery, DownloadStatsView, MonthlyProtocolTotal, ProtocolTotal, SpeedPoint,
};

use super::dialogs::date_time_picker::{ClearPolicy, DateTimePicker, PastPolicy};
use super::motion::{mo_enter, spinning_icon, EnterPreset};
use super::theme::{font_scale, sp, tabular_nums, RisukoPalette};
use super::toast;
use super::widgets::{
    card_box, chip_btn, page_header, segmented_tabs, status_banner, IconBtn, SegTabItem,
};

const TOP_PROTOCOL_COUNT: usize = 5;
const MAX_SPEED_POINTS: usize = 1000;
const SPEED_STEP_SECONDS: i64 = 60;
const CHART_PAD_LEFT: f32 = 82.0;
const CHART_PAD_RIGHT: f32 = 16.0;
const CHART_PAD_TOP: f32 = 16.0;
const CHART_PAD_BOTTOM: f32 = 34.0;
const CHART_HEIGHT: f32 = 270.0;

const PRESETS: [(&str, i64); 5] = [
    ("1d", 24 * 60 * 60),
    ("7d", 7 * 24 * 60 * 60),
    ("30d", 30 * 24 * 60 * 60),
    ("6mo", 183 * 24 * 60 * 60),
    ("1yr", 365 * 24 * 60 * 60),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SplitMode {
    Overall,
    Protocol,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeriesMode {
    Download,
    Upload,
    Both,
}

impl SeriesMode {
    const ALL: [Self; 3] = [Self::Download, Self::Upload, Self::Both];

    fn id(self) -> &'static str {
        match self {
            Self::Download => "stats-dir-Down",
            Self::Upload => "stats-dir-Up",
            Self::Both => "stats-dir-Both",
        }
    }

    fn label_key(self) -> &'static str {
        match self {
            Self::Download => "stats.down",
            Self::Upload => "stats.up",
            Self::Both => "stats.both",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Download => 0,
            Self::Upload => 1,
            Self::Both => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpeedMetric {
    Download,
    Upload,
}

#[derive(Clone)]
struct SpeedLine {
    label: String,
    metric: SpeedMetric,
    color: Hsla,
    values: Vec<u64>,
    peak: u64,
}

#[derive(Clone)]
struct SpeedHoverState {
    bucket_index: usize,
    cursor_x: f32,
    cursor_y: f32,
}

struct StatsSummary {
    total_received: u64,
    peak_dl: u64,
    peak_dl_at: Option<i64>,
    peak_ul: u64,
    peak_ul_at: Option<i64>,
    top_protocol: Option<(String, u64, u32)>,
    month_count: usize,
    bucket_count: usize,
}

fn summarize_stats(data: Option<&DownloadStatsView>) -> StatsSummary {
    let Some(data) = data else {
        return StatsSummary {
            total_received: 0,
            peak_dl: 0,
            peak_dl_at: None,
            peak_ul: 0,
            peak_ul_at: None,
            top_protocol: None,
            month_count: 0,
            bucket_count: 0,
        };
    };
    let total_received: u64 = data
        .protocol_totals
        .iter()
        .map(|p| p.received_bytes)
        .fold(0u64, u64::saturating_add);
    let mut peak_dl = 0u64;
    let mut peak_dl_at = None;
    let mut peak_ul = 0u64;
    let mut peak_ul_at = None;
    for pt in &data.speed {
        let dl: u64 = pt
            .protocols
            .iter()
            .map(|p| p.download_speed)
            .fold(0u64, u64::saturating_add);
        let ul: u64 = pt
            .protocols
            .iter()
            .map(|p| p.upload_speed)
            .fold(0u64, u64::saturating_add);
        if dl > peak_dl {
            peak_dl = dl;
            peak_dl_at = Some(pt.minute);
        }
        if ul > peak_ul {
            peak_ul = ul;
            peak_ul_at = Some(pt.minute);
        }
    }
    let top_protocol = data
        .protocol_totals
        .iter()
        .max_by_key(|p| p.received_bytes)
        .filter(|p| p.received_bytes > 0)
        .map(|p| {
            let pct = if total_received > 0 {
                ((p.received_bytes as f64 / total_received as f64) * 100.0).round() as u32
            } else {
                0
            };
            (p.protocol.clone(), p.received_bytes, pct)
        });
    StatsSummary {
        total_received,
        peak_dl,
        peak_dl_at,
        peak_ul,
        peak_ul_at,
        top_protocol,
        month_count: data.monthly.len(),
        bucket_count: data.speed.len(),
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn preset_key(tag: &str) -> &'static str {
    match tag {
        "1d" => "stats.preset-1d",
        "7d" => "stats.preset-7d",
        "30d" => "stats.preset-30d",
        "6mo" => "stats.preset-6mo",
        _ => "stats.preset-1yr",
    }
}

pub struct StatsView {
    core: Arc<RisukoCore>,
    start_at: i64,
    end_at: i64,
    active_preset: Option<usize>,
    start_picker: Entity<DateTimePicker>,
    end_picker: Entity<DateTimePicker>,
    split_mode: SplitMode,
    series_mode: SeriesMode,
    expanded_protocols: bool,
    show_tick_labels: bool,
    stats: Option<DownloadStatsView>,
    error: Option<String>,
    loading: bool,
    reload_seq: u64,
    chart_bounds: Rc<Cell<Bounds<Pixels>>>,
    hover: Option<SpeedHoverState>,
}

impl StatsView {
    pub fn new(core: Arc<RisukoCore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let end_at = now_secs();
        let start_at = end_at - PRESETS[2].1;
        let t = core.i18n();
        let weak_s = cx.weak_entity();
        let weak_e = cx.weak_entity();
        let start_picker = cx.new(|_| {
            DateTimePicker::new(
                core.clone(),
                "stats-start-picker",
                t.t("stats.start"),
                Some(start_at.max(0) as u64),
                PastPolicy::Allow,
                ClearPolicy::Required,
            )
            .on_change(move |val, w, cx| {
                if let Some(secs) = val {
                    let _ = weak_s.update(cx, |v, cx| {
                        v.start_at = secs as i64;
                        v.active_preset = None;
                        v.reload(w, cx);
                    });
                }
            })
        });
        let end_picker = cx.new(|_| {
            DateTimePicker::new(
                core.clone(),
                "stats-end-picker",
                t.t("stats.end"),
                Some(end_at.max(0) as u64),
                PastPolicy::Allow,
                ClearPolicy::Required,
            )
            .on_change(move |val, w, cx| {
                if let Some(secs) = val {
                    let _ = weak_e.update(cx, |v, cx| {
                        v.end_at = secs as i64;
                        v.active_preset = None;
                        v.reload(w, cx);
                    });
                }
            })
        });
        let mut s = Self {
            core,
            start_at,
            end_at,
            active_preset: Some(2),
            start_picker,
            end_picker,
            split_mode: SplitMode::Overall,
            series_mode: SeriesMode::Both,
            expanded_protocols: false,
            show_tick_labels: true,
            stats: None,
            error: None,
            loading: false,
            reload_seq: 0,
            chart_bounds: Rc::new(Cell::new(Bounds::default())),
            hover: None,
        };
        s.reload(window, cx);
        s
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_seq = self.reload_seq.wrapping_add(1);
        let seq = self.reload_seq;
        let start = self.start_at.min(self.end_at);
        let end = self.start_at.max(self.end_at);
        let query = DownloadStatsQuery {
            start,
            end,
            start_month: epoch_to_year_month(start),
            end_month: epoch_to_year_month(end),
        };
        self.loading = true;
        self.error = None;
        self.hover = None;
        cx.notify();
        toast::spawn_core_result(
            &self.core,
            move |core| async move { core.get_download_stats(query).await },
            window,
            cx,
            move |v, res, _, cx| {
                if v.reload_seq != seq {
                    return;
                }
                v.loading = false;
                match res {
                    Ok(data) => {
                        v.stats = Some(data);
                        v.error = None;
                    }
                    Err(e) => {
                        let msg = if e.trim().is_empty() {
                            v.core.i18n().t("stats.load-failed")
                        } else {
                            e
                        };
                        v.error = Some(msg);
                    }
                }
                cx.notify();
            },
        );
    }

    fn apply_preset(
        &mut self,
        preset_idx: usize,
        seconds: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let end = now_secs();
        let start = end - seconds;
        self.start_at = start;
        self.end_at = end;
        self.active_preset = Some(preset_idx);
        self.start_picker
            .update(cx, |p, cx| p.set_value(Some(start.max(0) as u64), cx));
        self.end_picker
            .update(cx, |p, cx| p.set_value(Some(end.max(0) as u64), cx));
        self.reload(window, cx);
    }

    fn render_header_actions(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut presets = h_flex().flex_row_dir(cx).items_center().gap(px(4.));
        for (idx, (tag, seconds)) in PRESETS.iter().copied().enumerate() {
            let active = self.active_preset == Some(idx);
            presets = presets.child(chip_btn(
                SharedString::from(format!("stats-preset-{tag}")),
                t.t(preset_key(tag)),
                active,
                false,
                palette,
                cx.listener(move |this, _, w, cx| this.apply_preset(idx, seconds, w, cx)),
            ));
        }
        let refresh = if self.loading {
            h_flex()
                .size(px(26.))
                .items_center()
                .justify_center()
                .child(spinning_icon(
                    IconName::RefreshCw,
                    px(13.),
                    palette.text_3,
                    "stats-refresh-spin",
                    cx,
                ))
                .into_any_element()
        } else {
            IconBtn::new("stats-refresh-btn", IconName::RefreshCw)
                .tooltip(t.t("task.media-format-refresh"))
                .on_click(cx.listener(|this, _, w, cx| this.reload(w, cx)))
                .render(palette)
        };
        h_flex()
            .flex_row_dir(cx)
            .items_center()
            .gap(px(8.))
            .child(presets)
            .child(refresh)
    }

    fn render_range_bar(&self, t: &I18n, palette: RisukoPalette, cx: &App) -> Div {
        h_flex()
            .flex_row_dir(cx)
            .w_full()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .px(px(14.))
            .py(px(10.))
            .rounded(px(8.))
            .bg(palette.surface_1)
            .border_1()
            .border_color(palette.border)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        Icon::new(IconName::Clock)
                            .size(px(14.))
                            .text_color(palette.text_3)
                            .flex_shrink_0(),
                    )
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(sp(11.5))
                                    .font_medium()
                                    .text_color(palette.text_3)
                                    .child(t.t("stats.start")),
                            )
                            .child(div().w(px(190.)).child(self.start_picker.clone())),
                    )
                    .child(
                        div()
                            .text_size(sp(12.))
                            .text_color(palette.text_3)
                            .child("→"),
                    )
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(sp(11.5))
                                    .font_medium()
                                    .text_color(palette.text_3)
                                    .child(t.t("stats.end")),
                            )
                            .child(div().w(px(190.)).child(self.end_picker.clone())),
                    ),
            )
    }

    fn render_speed_controls(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let rtl = t.is_rtl();
        let split_tabs = div().w(px(154.)).child(segmented_tabs(
            "stats-split-pill",
            usize::from(self.split_mode == SplitMode::Protocol),
            vec![
                SegTabItem::new(
                    "stats-split-overall",
                    t.t("stats.overall"),
                    cx.listener(|this, _, _, cx| {
                        this.split_mode = SplitMode::Overall;
                        this.hover = None;
                        cx.notify();
                    }),
                ),
                SegTabItem::new(
                    "stats-split-protocol",
                    t.t("stats.protocol"),
                    cx.listener(|this, _, _, cx| {
                        this.split_mode = SplitMode::Protocol;
                        this.hover = None;
                        cx.notify();
                    }),
                ),
            ],
            rtl,
            palette,
            window,
            cx,
        ));
        let dir_items: Vec<SegTabItem> = SeriesMode::ALL
            .iter()
            .copied()
            .map(|d| {
                SegTabItem::new(
                    d.id(),
                    t.t(d.label_key()),
                    cx.listener(move |this, _, _, cx| {
                        this.series_mode = d;
                        this.hover = None;
                        cx.notify();
                    }),
                )
            })
            .collect();
        let dir_tabs = div().w(px(168.)).child(segmented_tabs(
            "stats-dir-pill",
            self.series_mode.index(),
            dir_items,
            rtl,
            palette,
            window,
            cx,
        ));

        h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(split_tabs)
            .child(dir_tabs)
            .child(chip_btn(
                "stats-toggle-labels",
                t.t("stats.labels"),
                self.show_tick_labels,
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.show_tick_labels = !this.show_tick_labels;
                    cx.notify();
                }),
            ))
    }

    fn render_speed_stage(
        &self,
        bucket_times: Vec<f64>,
        lines: &[SpeedLine],
        speed_max: u64,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        let bounds_ref = self.chart_bounds.clone();
        let hover_idx = self.hover.as_ref().map(|h| h.bucket_index);
        let show_labels = self.show_tick_labels;
        let fill_areas = self.split_mode == SplitMode::Overall || lines.len() <= 2;
        let paint_lines = lines.to_vec();
        let paint_times = bucket_times.clone();
        let move_times = bucket_times.clone();
        let move_bounds = self.chart_bounds.clone();

        let tooltip = self.hover.as_ref().and_then(|h| {
            render_speed_tooltip(h, &bucket_times, lines, &self.chart_bounds, palette, cx)
        });

        div()
            .id("stats-speed-stage")
            .relative()
            .w_full()
            .h(px(CHART_HEIGHT))
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                let b = move_bounds.get();
                let w = f32::from(b.size.width);
                let plot_left = if this.show_tick_labels {
                    CHART_PAD_LEFT
                } else {
                    12.0
                };
                if w <= plot_left + CHART_PAD_RIGHT || move_times.is_empty() {
                    return;
                }
                let local_x = f32::from(ev.position.x - b.origin.x);
                let local_y = f32::from(ev.position.y - b.origin.y);
                let plot_w = w - plot_left - CHART_PAD_RIGHT;
                let clamped = local_x.clamp(plot_left, w - CHART_PAD_RIGHT);
                let ratio = f64::from((clamped - plot_left) / plot_w);
                let first = move_times[0];
                let span = move_times.last().copied().unwrap_or(first) - first;
                let idx = nearest_bucket_index(&move_times, first + ratio * span);
                let changed = this
                    .hover
                    .as_ref()
                    .is_none_or(|h| h.bucket_index != idx || (h.cursor_x - local_x).abs() > 2.0);
                if changed {
                    this.hover = Some(SpeedHoverState {
                        bucket_index: idx,
                        cursor_x: local_x,
                        cursor_y: local_y,
                    });
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered && this.hover.is_some() {
                    this.hover = None;
                    cx.notify();
                }
            }))
            .child(
                canvas(
                    move |bounds, _, _| {
                        bounds_ref.set(bounds);
                    },
                    move |bounds, _, window, cx| {
                        paint_speed_chart(
                            &SpeedChartPaint {
                                bounds,
                                times: &paint_times,
                                lines: &paint_lines,
                                speed_max,
                                hover_idx,
                                show_labels,
                                fill_areas,
                                palette,
                            },
                            window,
                            cx,
                        );
                    },
                )
                .size_full(),
            )
            .when_some(tooltip, |el, tip| el.child(tip))
    }

    fn render_speed_section(
        &self,
        visible_protos: &[String],
        color_order: &[String],
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let raw_speed = self
            .stats
            .as_ref()
            .map(|d| d.speed.as_slice())
            .unwrap_or(&[]);
        let buckets = bucket_by_time(raw_speed, MAX_SPEED_POINTS, SPEED_STEP_SECONDS);
        let (lines, speed_max) = build_speed_lines(
            &buckets,
            self.split_mode,
            self.series_mode,
            visible_protos,
            color_order,
            t,
        );
        let controls = self.render_speed_controls(t, palette, window, cx);
        let head = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .justify_between()
            .items_center()
            .gap(px(12.))
            .child(render_card_heading(
                IconName::Activity,
                t.t("stats.speed"),
                t.t_args(
                    "stats.bucket-count",
                    &[("count", &raw_speed.len().to_string())],
                ),
                palette,
                cx,
            ))
            .child(controls);

        let card = card_box(palette).p(px(18.)).gap(px(14.)).child(head);
        if self.loading && self.stats.is_none() {
            return card.child(render_loading_box(t.t("stats.loading"), palette, cx));
        }
        if lines.is_empty() {
            return card.child(render_empty_box(t.t("stats.speed-empty"), palette));
        }

        let bucket_times: Vec<f64> = buckets.iter().map(|b| b.time).collect();
        let stage = self.render_speed_stage(bucket_times, &lines, speed_max, palette, cx);

        let mut legend = h_flex().flex_row_dir(cx).flex_wrap().gap(px(8.));
        for line in &lines {
            let swatch = if line.metric == SpeedMetric::Upload {
                div().w(px(10.)).h(px(3.)).rounded_full().bg(line.color)
            } else {
                div().size(px(8.)).rounded_full().bg(line.color)
            };
            legend = legend.child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .gap(px(6.))
                    .px(px(9.))
                    .py(px(4.))
                    .rounded_full()
                    .bg(palette.surface_2)
                    .border_1()
                    .border_color(palette.border)
                    .text_size(sp(11.5))
                    .child(swatch)
                    .child(div().text_color(palette.text_2).child(line.label.clone()))
                    .child(
                        div()
                            .font_semibold()
                            .font_features(tabular_nums())
                            .text_color(palette.text_1)
                            .child(format!("{}/s", bytes_to_size(line.peak))),
                    ),
            );
        }

        card.child(stage).child(legend)
    }
    fn render_breakdown_row(
        &self,
        spec: BreakdownRowSpec<'_>,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let monthly_card = render_monthly_card(
            MonthlyCardProps {
                data: self.stats.as_ref(),
                loading: self.loading,
                expanded: self.expanded_protocols,
                visible_protos: spec.visible_protos,
                color_order: spec.color_order,
            },
            t,
            palette,
            cx,
        );
        let protocol_card = render_protocol_share_card(
            ProtocolShareProps {
                all_protos: spec.all_protos,
                total_received: spec.total_received,
                loading: self.loading,
                expanded: self.expanded_protocols,
                extra_count: spec.extra_count,
                visible_protos: spec.visible_protos,
                color_order: spec.color_order,
            },
            t,
            palette,
            cx,
        );
        if spec.wide {
            h_flex()
                .flex_row_dir(cx)
                .w_full()
                .items_start()
                .gap(px(16.))
                .child(
                    div()
                        .flex_grow(1.)
                        .flex_basis(relative(0.58))
                        .min_w_0()
                        .child(monthly_card),
                )
                .child(
                    div()
                        .flex_grow(1.)
                        .flex_basis(relative(0.42))
                        .min_w_0()
                        .child(protocol_card),
                )
        } else {
            v_flex()
                .w_full()
                .gap(px(16.))
                .child(monthly_card)
                .child(protocol_card)
        }
    }
}

struct BreakdownRowSpec<'a> {
    all_protos: &'a [ProtocolTotal],
    total_received: u64,
    extra_count: usize,
    visible_protos: &'a [String],
    color_order: &'a [String],
    wide: bool,
}

impl Render for StatsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let win_w = window.viewport_size().width;
        let wide = win_w >= px(820.);
        let all_protos = self
            .stats
            .as_ref()
            .map(|d| d.protocol_totals.as_slice())
            .unwrap_or(&[]);
        let extra_count = all_protos.len().saturating_sub(TOP_PROTOCOL_COUNT);
        let visible_protos: Vec<String> = if self.expanded_protocols {
            all_protos.iter().map(|p| p.protocol.clone()).collect()
        } else {
            all_protos
                .iter()
                .take(TOP_PROTOCOL_COUNT)
                .map(|p| p.protocol.clone())
                .collect()
        };
        let color_order: Vec<String> = visible_protos
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let summary = summarize_stats(self.stats.as_ref());
        let header = page_header(
            "stats-page-title",
            t.t("app.nav-stats"),
            None,
            Some(
                self.render_header_actions(&t, palette, cx)
                    .into_any_element(),
            ),
            win_w,
            palette,
            cx,
        );
        let kpi_strip = render_kpi_strip(&summary, &color_order, wide, &t, palette, cx);
        let speed_section =
            self.render_speed_section(&visible_protos, &color_order, &t, palette, window, cx);
        let breakdown_row = self.render_breakdown_row(
            BreakdownRowSpec {
                all_protos,
                total_received: summary.total_received,
                extra_count,
                visible_protos: &visible_protos,
                color_order: &color_order,
                wide,
            },
            &t,
            palette,
            cx,
        );

        let body_inner = v_flex()
            .w_full()
            .max_w(px(960.))
            .mx_auto()
            .px(px(28.))
            .py(px(18.))
            .gap(px(16.))
            .child(self.render_range_bar(&t, palette, cx))
            .when_some(self.error.clone(), |col, err| {
                col.child(status_banner(err, true, palette))
            })
            .child(kpi_strip)
            .child(speed_section)
            .child(breakdown_row);

        v_flex()
            .id("stats-view")
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(palette.bg)
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(mo_enter(
                        v_flex()
                            .id("stats-scroll")
                            .size_full()
                            .child(body_inner)
                            .overflow_y_scrollbar(),
                        "stats-body",
                        EnterPreset::TabEnter,
                        cx,
                    )),
            )
            .test_support()
    }
}

fn render_card_heading(
    icon: IconName,
    title: String,
    subtitle: String,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    h_flex()
        .flex_row_dir(cx)
        .items_center()
        .gap(px(10.))
        .child(
            h_flex()
                .size(px(28.))
                .rounded(px(7.))
                .bg(palette.surface_2)
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .child(Icon::new(icon).size(px(14.)).text_color(palette.text_2)),
        )
        .child(
            v_flex()
                .gap(px(1.))
                .child(
                    div()
                        .text_size(sp(13.5))
                        .font_semibold()
                        .text_color(palette.text_1)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(sp(11.5))
                        .text_color(palette.text_3)
                        .child(subtitle),
                ),
        )
}

struct KpiCardSpec {
    icon: IconName,
    accent: Hsla,
    label: String,
    value: String,
    sub: String,
}

fn render_kpi_card(spec: KpiCardSpec, palette: RisukoPalette, cx: &App) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .p(px(14.))
        .gap(px(8.))
        .rounded(px(8.))
        .bg(palette.surface_1)
        .border_1()
        .border_color(palette.border)
        .child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .justify_between()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(sp(11.5))
                        .font_medium()
                        .text_color(palette.text_3)
                        .truncate()
                        .child(spec.label),
                )
                .child(
                    h_flex()
                        .size(px(22.))
                        .rounded(px(6.))
                        .bg(spec.accent.opacity(0.14))
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .child(Icon::new(spec.icon).size(px(12.)).text_color(spec.accent)),
                ),
        )
        .child(
            div()
                .text_size(sp(20.))
                .font_bold()
                .font_features(tabular_nums())
                .text_color(palette.text_1)
                .truncate()
                .child(spec.value),
        )
        .child(
            div()
                .text_size(sp(11.))
                .font_features(tabular_nums())
                .text_color(palette.text_3)
                .truncate()
                .child(spec.sub),
        )
}

fn render_kpi_strip(
    summary: &StatsSummary,
    color_order: &[String],
    wide: bool,
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> impl IntoElement {
    let dl_accent: Hsla = rgb(0x14b8a6).into();
    let ul_accent: Hsla = rgb(0xfb923c).into();
    let (top_val, top_sub, top_accent) = match &summary.top_protocol {
        Some((proto, bytes, pct)) => (
            protocol_label(proto, t),
            format!("{} · {pct}%", bytes_to_size(*bytes)),
            color_for_protocol(proto, SpeedMetric::Download, color_order),
        ),
        None => ("—".to_string(), t.t("stats.empty"), palette.text_3),
    };
    let dl_sub = summary
        .peak_dl_at
        .map(format_short_date_time)
        .unwrap_or_else(|| {
            t.t_args(
                "stats.bucket-count",
                &[("count", &summary.bucket_count.to_string())],
            )
        });
    let ul_sub = summary
        .peak_ul_at
        .map(format_short_date_time)
        .unwrap_or_else(|| "—".to_string());

    let c1 = render_kpi_card(
        KpiCardSpec {
            icon: IconName::Download,
            accent: palette.primary,
            label: t.t("stats.received"),
            value: bytes_to_size(summary.total_received),
            sub: t.t_args(
                "stats.month-count",
                &[("count", &summary.month_count.to_string())],
            ),
        },
        palette,
        cx,
    );
    let c2 = render_kpi_card(
        KpiCardSpec {
            icon: IconName::ArrowDown,
            accent: dl_accent,
            label: format!("{} · {}", t.t("stats.speed"), t.t("stats.down")),
            value: format!("{}/s", bytes_to_size(summary.peak_dl)),
            sub: dl_sub,
        },
        palette,
        cx,
    );
    let c3 = render_kpi_card(
        KpiCardSpec {
            icon: IconName::ArrowUp,
            accent: ul_accent,
            label: format!("{} · {}", t.t("stats.speed"), t.t("stats.up")),
            value: format!("{}/s", bytes_to_size(summary.peak_ul)),
            sub: ul_sub,
        },
        palette,
        cx,
    );
    let c4 = render_kpi_card(
        KpiCardSpec {
            icon: IconName::Network,
            accent: top_accent,
            label: t.t("stats.protocol"),
            value: top_val,
            sub: top_sub,
        },
        palette,
        cx,
    );

    let inner = if wide {
        h_flex()
            .flex_row_dir(cx)
            .w_full()
            .gap(px(12.))
            .child(c1)
            .child(c2)
            .child(c3)
            .child(c4)
    } else {
        v_flex()
            .w_full()
            .gap(px(12.))
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .w_full()
                    .gap(px(12.))
                    .child(c1)
                    .child(c2),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .w_full()
                    .gap(px(12.))
                    .child(c3)
                    .child(c4),
            )
    };
    div()
        .id("stats-kpi-strip")
        .w_full()
        .child(inner)
        .test_support()
}

struct MonthlyCardProps<'a> {
    data: Option<&'a DownloadStatsView>,
    loading: bool,
    expanded: bool,
    visible_protos: &'a [String],
    color_order: &'a [String],
}

fn render_monthly_card(
    props: MonthlyCardProps<'_>,
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let monthly = props.data.map(|d| d.monthly.as_slice()).unwrap_or(&[]);
    let head = render_card_heading(
        IconName::LayoutList,
        t.t("stats.received"),
        t.t_args(
            "stats.month-count",
            &[("count", &monthly.len().to_string())],
        ),
        palette,
        cx,
    );
    let card = card_box(palette).p(px(18.)).gap(px(14.)).child(head);
    if props.loading && props.data.is_none() {
        return card.child(render_loading_box(t.t("stats.loading"), palette, cx));
    }
    if monthly.is_empty() {
        return card.child(render_empty_box(t.t("stats.empty"), palette));
    }
    let max_month_total = monthly.iter().map(|m| m.total).max().unwrap_or(1).max(1);
    let mut chart = v_flex().w_full().gap(px(10.));
    for row in monthly {
        chart = chart.child(render_month_bar_row(
            row,
            max_month_total,
            props.expanded,
            props.visible_protos,
            props.color_order,
            t,
            palette,
            cx,
        ));
    }
    card.child(chart)
}

#[expect(
    clippy::too_many_arguments,
    reason = "month bar rendering needs row, scale max, expansion state, protocol lists, and theme"
)]
fn render_month_bar_row(
    row: &MonthlyProtocolTotal,
    max_month_total: u64,
    expanded: bool,
    visible_protos: &[String],
    color_order: &[String],
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let by_proto: BTreeMap<&str, u64> = row
        .protocols
        .iter()
        .map(|p| (p.protocol.as_str(), p.received_bytes))
        .collect();
    let row_scale = (row.total as f32 / max_month_total.max(1) as f32).clamp(0.02, 1.0);
    let mut visible_total = 0u64;
    let mut fill_bar = h_flex()
        .h_full()
        .w(relative(row_scale))
        .rounded(px(4.))
        .overflow_hidden();

    for proto in visible_protos {
        let val = by_proto.get(proto.as_str()).copied().unwrap_or(0);
        visible_total = visible_total.saturating_add(val);
        if val == 0 || row.total == 0 {
            continue;
        }
        let frac = (val as f32 / row.total as f32).clamp(0.0, 1.0);
        let pct = (frac * 100.0).round() as u32;
        let tip = SharedString::from(format!(
            "{}: {} ({pct}%)",
            protocol_label(proto, t),
            bytes_to_size(val)
        ));
        fill_bar = fill_bar.child(
            div()
                .id(SharedString::from(format!("mbar-{}-{proto}", row.month)))
                .h_full()
                .w(relative(frac))
                .bg(color_for_protocol(
                    proto,
                    SpeedMetric::Download,
                    color_order,
                ))
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .tooltip_show_delay(Duration::from_millis(120)),
        );
    }
    if !expanded {
        let other = row.total.saturating_sub(visible_total);
        if other > 0 && row.total > 0 {
            let frac = (other as f32 / row.total as f32).clamp(0.0, 1.0);
            let pct = (frac * 100.0).round() as u32;
            let tip = SharedString::from(format!(
                "{}: {} ({pct}%)",
                protocol_label("other", t),
                bytes_to_size(other)
            ));
            fill_bar = fill_bar.child(
                div()
                    .id(SharedString::from(format!("mbar-{}-other", row.month)))
                    .h_full()
                    .w(relative(frac))
                    .bg(color_for_protocol(
                        "other",
                        SpeedMetric::Download,
                        color_order,
                    ))
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .tooltip_show_delay(Duration::from_millis(120)),
            );
        }
    }

    let track = h_flex()
        .flex_1()
        .min_w_0()
        .h(px(18.))
        .rounded(px(5.))
        .bg(palette.surface_2)
        .overflow_hidden()
        .child(fill_bar);

    h_flex()
        .flex_row_dir(cx)
        .w_full()
        .items_center()
        .gap(px(10.))
        .child(
            div()
                .w(px(66.))
                .flex_shrink_0()
                .text_size(sp(12.))
                .font_features(tabular_nums())
                .text_color(palette.text_2)
                .child(row.month.clone()),
        )
        .child(track)
        .child(
            div()
                .w(px(78.))
                .flex_shrink_0()
                .text_right()
                .text_size(sp(12.))
                .font_medium()
                .font_features(tabular_nums())
                .text_color(palette.text_1)
                .child(bytes_to_size(row.total)),
        )
}

struct ProtocolShareProps<'a> {
    all_protos: &'a [ProtocolTotal],
    total_received: u64,
    loading: bool,
    expanded: bool,
    extra_count: usize,
    visible_protos: &'a [String],
    color_order: &'a [String],
}

fn render_protocol_share_card(
    props: ProtocolShareProps<'_>,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<StatsView>,
) -> gpui_kit::AnyElement {
    let mut head = h_flex()
        .flex_row_dir(cx)
        .w_full()
        .justify_between()
        .items_center()
        .gap(px(10.))
        .child(render_card_heading(
            IconName::Network,
            t.t("stats.protocol"),
            bytes_to_size(props.total_received),
            palette,
            cx,
        ));
    if props.extra_count > 0 {
        let lbl = if props.expanded {
            t.t("stats.collapse")
        } else {
            t.t_args("stats.expand", &[("count", &props.extra_count.to_string())])
        };
        head = head.child(
            div()
                .id("stats-expand-protos")
                .cursor_pointer()
                .text_size(sp(12.))
                .font_medium()
                .text_color(palette.primary)
                .hover(|s| s.opacity(0.8))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.expanded_protocols = !this.expanded_protocols;
                    this.hover = None;
                    cx.notify();
                }))
                .child(lbl),
        );
    }

    let card = card_box(palette)
        .id("stats-protocol-card")
        .p(px(18.))
        .gap(px(14.))
        .child(head);
    if props.loading && props.all_protos.is_empty() {
        return card
            .child(render_loading_box(t.t("stats.loading"), palette, cx))
            .test_support()
            .into_any_element();
    }
    if props.all_protos.is_empty() || props.total_received == 0 {
        return card
            .child(render_empty_box(t.t("stats.empty"), palette))
            .test_support()
            .into_any_element();
    }

    let mut items: Vec<(String, u64)> = Vec::new();
    let mut visible_sum = 0u64;
    for proto in props.visible_protos {
        let bytes = props
            .all_protos
            .iter()
            .find(|p| &p.protocol == proto)
            .map(|p| p.received_bytes)
            .unwrap_or(0);
        visible_sum = visible_sum.saturating_add(bytes);
        if bytes > 0 {
            items.push((proto.clone(), bytes));
        }
    }
    if !props.expanded {
        let other = props.total_received.saturating_sub(visible_sum);
        if other > 0 {
            items.push(("other".to_string(), other));
        }
    }

    let mut ribbon = h_flex()
        .w_full()
        .h(px(10.))
        .rounded_full()
        .bg(palette.surface_2)
        .overflow_hidden();
    for (proto, bytes) in &items {
        let frac = (*bytes as f32 / props.total_received.max(1) as f32).clamp(0.0, 1.0);
        ribbon = ribbon.child(div().h_full().w(relative(frac)).bg(color_for_protocol(
            proto,
            SpeedMetric::Download,
            props.color_order,
        )));
    }

    let mut list = v_flex().w_full().gap(px(10.));
    for (proto, bytes) in &items {
        list = list.child(render_protocol_share_row(
            proto,
            *bytes,
            props.total_received,
            props.color_order,
            t,
            palette,
            cx,
        ));
    }

    card.child(ribbon)
        .child(list)
        .test_support()
        .into_any_element()
}

fn render_protocol_share_row(
    proto: &str,
    bytes: u64,
    total_received: u64,
    color_order: &[String],
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let frac = (bytes as f32 / total_received.max(1) as f32).clamp(0.0, 1.0);
    let pct = (frac * 100.0).round() as u32;
    let col = color_for_protocol(proto, SpeedMetric::Download, color_order);
    v_flex()
        .w_full()
        .gap(px(4.))
        .child(
            h_flex()
                .flex_row_dir(cx)
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    h_flex()
                        .flex_row_dir(cx)
                        .items_center()
                        .gap(px(7.))
                        .min_w_0()
                        .child(div().size(px(8.)).rounded_full().bg(col).flex_shrink_0())
                        .child(
                            div()
                                .text_size(sp(12.5))
                                .font_medium()
                                .text_color(palette.text_1)
                                .truncate()
                                .child(protocol_label(proto, t)),
                        ),
                )
                .child(
                    h_flex()
                        .flex_row_dir(cx)
                        .items_center()
                        .gap(px(8.))
                        .flex_shrink_0()
                        .font_features(tabular_nums())
                        .child(
                            div()
                                .text_size(sp(11.5))
                                .text_color(palette.text_3)
                                .child(format!("{pct}%")),
                        )
                        .child(
                            div()
                                .text_size(sp(12.))
                                .font_medium()
                                .text_color(palette.text_2)
                                .child(bytes_to_size(bytes)),
                        ),
                ),
        )
        .child(
            div()
                .w_full()
                .h(px(4.))
                .rounded_full()
                .bg(palette.surface_2)
                .overflow_hidden()
                .child(div().h_full().w(relative(frac)).rounded_full().bg(col)),
        )
}

fn render_loading_box(msg: String, palette: RisukoPalette, cx: &App) -> Div {
    h_flex()
        .w_full()
        .py(px(30.))
        .px(px(16.))
        .gap(px(8.))
        .items_center()
        .justify_center()
        .rounded(px(8.))
        .border_1()
        .border_dashed()
        .border_color(palette.border_strong)
        .text_size(sp(13.))
        .text_color(palette.text_3)
        .child(spinning_icon(
            IconName::LoaderCircle,
            px(15.),
            palette.text_3,
            "stats-loading-spin",
            cx,
        ))
        .child(msg)
}

fn render_empty_box(msg: String, palette: RisukoPalette) -> Div {
    div()
        .w_full()
        .py(px(30.))
        .px(px(16.))
        .rounded(px(8.))
        .border_1()
        .border_dashed()
        .border_color(palette.border_strong)
        .text_center()
        .text_size(sp(13.))
        .text_color(palette.text_3)
        .child(msg)
}

fn render_speed_tooltip(
    hover: &SpeedHoverState,
    times: &[f64],
    lines: &[SpeedLine],
    bounds_cell: &Cell<Bounds<Pixels>>,
    palette: RisukoPalette,
    cx: &App,
) -> Option<Div> {
    let ts = *times.get(hover.bucket_index)?;
    let mut rows: Vec<(&SpeedLine, u64)> = lines
        .iter()
        .map(|l| (l, l.values.get(hover.bucket_index).copied().unwrap_or(0)))
        .collect();
    rows.sort_by_key(|a| std::cmp::Reverse(a.1));

    let b = bounds_cell.get();
    let stage_w = f32::from(b.size.width).max(320.0);
    let tip_w = 216.0_f32;
    let left = if hover.cursor_x + tip_w + 18.0 <= stage_w {
        hover.cursor_x + 12.0
    } else {
        (hover.cursor_x - tip_w - 12.0).max(8.0)
    };
    let est_h = (34.0 + rows.len() as f32 * 21.0).min(CHART_HEIGHT - 16.0);
    let top = (hover.cursor_y + 10.0).min((CHART_HEIGHT - est_h - 8.0).max(8.0));

    let mut box_el = v_flex()
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(tip_w))
        .p(px(10.))
        .gap(px(5.))
        .rounded(px(8.))
        .bg(palette.popover)
        .border_1()
        .border_color(palette.border_strong)
        .shadow_lg()
        .child(
            div()
                .text_size(sp(11.5))
                .font_semibold()
                .font_features(tabular_nums())
                .text_color(palette.text_1)
                .child(format_short_date_time(ts.round() as i64)),
        );
    for (line, val) in rows {
        box_el = box_el.child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .justify_between()
                .gap(px(8.))
                .text_size(sp(11.5))
                .child(
                    h_flex()
                        .flex_row_dir(cx)
                        .items_center()
                        .gap(px(6.))
                        .min_w_0()
                        .child(div().size(px(7.)).rounded_full().bg(line.color))
                        .child(
                            div()
                                .text_color(palette.text_2)
                                .truncate()
                                .child(line.label.clone()),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font_semibold()
                        .font_features(tabular_nums())
                        .text_color(palette.text_1)
                        .child(format!("{}/s", bytes_to_size(val))),
                ),
        );
    }
    Some(box_el)
}

struct SpeedChartPaint<'a> {
    bounds: Bounds<Pixels>,
    times: &'a [f64],
    lines: &'a [SpeedLine],
    speed_max: u64,
    hover_idx: Option<usize>,
    show_labels: bool,
    fill_areas: bool,
    palette: RisukoPalette,
}

fn paint_speed_grid(
    spec: &SpeedChartPaint<'_>,
    plot_left: f32,
    plot_right: f32,
    plot_bottom: f32,
    plot_h: f32,
    window: &mut Window,
    cx: &mut App,
) {
    let plot_w = (plot_right - plot_left).max(1.0);
    for (idx, ratio) in [0.0_f32, 0.333, 0.667, 1.0].into_iter().enumerate() {
        let y = plot_bottom - plot_h * ratio;
        if idx == 0 {
            window.paint_quad(fill(
                Bounds::new(
                    point(
                        spec.bounds.origin.x + px(plot_left),
                        spec.bounds.origin.y + px(y),
                    ),
                    size(px(plot_w), px(1.0)),
                ),
                spec.palette.border,
            ));
        } else {
            let mut grid = PathBuilder::stroke(px(1.0)).dash_array(&[px(4.), px(4.)]);
            grid.move_to(point(
                spec.bounds.origin.x + px(plot_left),
                spec.bounds.origin.y + px(y),
            ));
            grid.line_to(point(
                spec.bounds.origin.x + px(plot_right),
                spec.bounds.origin.y + px(y),
            ));
            if let Ok(path) = grid.build() {
                window.paint_path(path, spec.palette.border.opacity(0.75));
            }
        }
        if spec.show_labels {
            let val = (spec.speed_max as f64 * f64::from(ratio)).round() as u64;
            let text = format!("{}/s", bytes_to_size(val));
            paint_small_label(
                &text,
                spec.bounds.origin.x + px(4.0),
                spec.bounds.origin.y + px(y - 6.0),
                spec.palette.text_3,
                window,
                cx,
            );
        }
    }
}

fn paint_speed_chart(spec: &SpeedChartPaint<'_>, window: &mut Window, cx: &mut App) {
    let &SpeedChartPaint {
        bounds,
        times,
        lines,
        speed_max,
        hover_idx,
        show_labels,
        fill_areas,
        palette,
    } = spec;
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let plot_left = if show_labels { CHART_PAD_LEFT } else { 12.0 };
    let plot_right = width - CHART_PAD_RIGHT;
    let plot_w = (plot_right - plot_left).max(1.0);
    let plot_top = CHART_PAD_TOP;
    let plot_bottom =
        (height - if show_labels { CHART_PAD_BOTTOM } else { 14.0 }).max(plot_top + 1.0);
    let plot_h = plot_bottom - plot_top;

    paint_speed_grid(spec, plot_left, plot_right, plot_bottom, plot_h, window, cx);

    if times.is_empty() {
        return;
    }
    let first = times[0];
    let span = times.last().copied().unwrap_or(first) - first;
    let x_for = |t: f64| -> f32 {
        if span > 0.0 {
            plot_left + (((t - first) / span) as f32) * plot_w
        } else {
            plot_left
        }
    };
    let y_for = |v: u64| -> f32 {
        let frac = (v as f32 / speed_max.max(1) as f32).clamp(0.0, 1.0);
        plot_bottom - frac * plot_h
    };

    if show_labels {
        let tick_times: Vec<f64> = if times.len() < 4 {
            times.to_vec()
        } else {
            (0..4).map(|s| first + span * (s as f64 / 3.0)).collect()
        };
        for (i, t_val) in tick_times.iter().enumerate() {
            let lbl = format_short_date_time(t_val.round() as i64);
            let tx = x_for(*t_val);
            let x_pos = if i + 1 == tick_times.len() && tick_times.len() > 1 {
                (tx - 64.0).max(plot_left)
            } else {
                (tx - 24.0).clamp(plot_left, (plot_right - 64.0).max(plot_left))
            };
            paint_small_label(
                &lbl,
                bounds.origin.x + px(x_pos),
                bounds.origin.y + px(plot_bottom + 8.0),
                palette.text_3,
                window,
                cx,
            );
        }
    }

    for line in lines {
        paint_speed_series(
            bounds,
            times,
            line,
            plot_bottom,
            fill_areas && line.metric == SpeedMetric::Download,
            &x_for,
            &y_for,
            window,
        );
    }

    if let Some(idx) = hover_idx {
        paint_speed_hover(spec, idx, plot_top, plot_h, &x_for, &y_for, window);
    }
}

fn paint_speed_hover(
    spec: &SpeedChartPaint<'_>,
    idx: usize,
    plot_top: f32,
    plot_h: f32,
    x_for: &impl Fn(f64) -> f32,
    y_for: &impl Fn(u64) -> f32,
    window: &mut Window,
) {
    let Some(&t_val) = spec.times.get(idx) else {
        return;
    };
    let hx = x_for(t_val);
    window.paint_quad(fill(
        Bounds::new(
            point(
                spec.bounds.origin.x + px(hx),
                spec.bounds.origin.y + px(plot_top),
            ),
            size(px(1.0), px(plot_h)),
        ),
        spec.palette.primary.opacity(0.45),
    ));
    for line in spec.lines {
        let val = line.values.get(idx).copied().unwrap_or(0);
        let hy = y_for(val);
        window.paint_quad(
            fill(
                Bounds::new(
                    point(
                        spec.bounds.origin.x + px(hx - 6.0),
                        spec.bounds.origin.y + px(hy - 6.0),
                    ),
                    size(px(12.0), px(12.0)),
                ),
                line.color.opacity(0.22),
            )
            .corner_radii(gpui_kit::Corners::all(px(6.0))),
        );
        window.paint_quad(
            fill(
                Bounds::new(
                    point(
                        spec.bounds.origin.x + px(hx - 3.0),
                        spec.bounds.origin.y + px(hy - 3.0),
                    ),
                    size(px(6.0), px(6.0)),
                ),
                line.color,
            )
            .corner_radii(gpui_kit::Corners::all(px(3.0))),
        );
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "chart painting needs bounds, timestamps, series, baseline, coordinate mappers, and window"
)]
fn paint_speed_series(
    bounds: Bounds<Pixels>,
    times: &[f64],
    line: &SpeedLine,
    plot_bottom: f32,
    fill_area: bool,
    x_for: &impl Fn(f64) -> f32,
    y_for: &impl Fn(u64) -> f32,
    window: &mut Window,
) {
    let n = times.len().min(line.values.len());
    if n == 0 {
        return;
    }
    if n == 1 {
        let px0 = bounds.origin.x + px(x_for(times[0]));
        let py0 = bounds.origin.y + px(y_for(line.values[0]));
        window.paint_quad(fill(
            Bounds::new(point(px0, py0 - px(1.0)), size(px(4.0), px(2.0))),
            line.color,
        ));
        return;
    }
    if fill_area {
        let mut area = PathBuilder::fill();
        let x0 = bounds.origin.x + px(x_for(times[0]));
        let base_y = bounds.origin.y + px(plot_bottom);
        area.move_to(point(x0, base_y));
        for i in 0..n {
            area.line_to(point(
                bounds.origin.x + px(x_for(times[i])),
                bounds.origin.y + px(y_for(line.values[i])),
            ));
        }
        area.line_to(point(bounds.origin.x + px(x_for(times[n - 1])), base_y));
        area.close();
        if let Ok(path) = area.build() {
            window.paint_path(path, line.color.opacity(0.11));
        }
    }
    let mut pb = PathBuilder::stroke(px(2.0));
    if line.metric == SpeedMetric::Upload {
        pb = pb.dash_array(&[px(5.), px(4.)]);
    }
    pb.move_to(point(
        bounds.origin.x + px(x_for(times[0])),
        bounds.origin.y + px(y_for(line.values[0])),
    ));
    for i in 1..n {
        pb.line_to(point(
            bounds.origin.x + px(x_for(times[i])),
            bounds.origin.y + px(y_for(line.values[i])),
        ));
    }
    if let Ok(path) = pb.build() {
        window.paint_path(path, line.color);
    }
}

fn paint_small_label(
    text: &str,
    x: Pixels,
    y: Pixels,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let scale = font_scale(cx);
    let font_size = px(10.5 * scale);
    let run = TextRun {
        len: text.len(),
        font: window.text_style().font(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window.text_system().shape_line(
        SharedString::from(text.to_string()),
        font_size,
        &[run],
        None,
    );
    let _ = shaped.paint(
        point(x, y),
        px(14.0 * scale),
        gpui_kit::TextAlign::Left,
        None,
        window,
        cx,
    );
}

fn bucket_by_time(
    items: &[SpeedPoint],
    max_points: usize,
    step_secs: i64,
) -> Vec<TimeBucket<SpeedPoint>> {
    downsample_by_time(items, max_points, step_secs as f64, |p| p.minute as f64)
}

fn nearest_bucket_index(times: &[f64], target: f64) -> usize {
    if times.len() <= 1 {
        return 0;
    }
    let mut low = 0usize;
    let mut high = times.len() - 1;
    while low < high {
        let mid = (low + high) >> 1;
        if times[mid] < target {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    if low > 0 && (target - times[low - 1]) <= (times[low] - target) {
        low - 1
    } else {
        low
    }
}

fn build_speed_lines(
    buckets: &[TimeBucket<SpeedPoint>],
    split_mode: SplitMode,
    series_mode: SeriesMode,
    visible_protos: &[String],
    color_order: &[String],
    t: &I18n,
) -> (Vec<SpeedLine>, u64) {
    if buckets.is_empty() {
        return (Vec::new(), 1);
    }
    let protocols: Vec<String> = match split_mode {
        SplitMode::Overall => vec!["overall".to_string()],
        SplitMode::Protocol => visible_protos.to_vec(),
    };
    let metrics: Vec<SpeedMetric> = match series_mode {
        SeriesMode::Download => vec![SpeedMetric::Download],
        SeriesMode::Upload => vec![SpeedMetric::Upload],
        SeriesMode::Both => vec![SpeedMetric::Download, SpeedMetric::Upload],
    };
    let slots: BTreeMap<&str, usize> = protocols
        .iter()
        .enumerate()
        .map(|(i, p)| (p.as_str(), i))
        .collect();
    let overall_slot = slots.get("overall").copied();
    let mut peak_dl = vec![vec![0u64; buckets.len()]; protocols.len()];
    let mut peak_ul = vec![vec![0u64; buckets.len()]; protocols.len()];

    for (bi, bucket) in buckets.iter().enumerate() {
        for point in &bucket.items {
            let mut dl = vec![0u64; protocols.len()];
            let mut ul = vec![0u64; protocols.len()];
            for p in &point.protocols {
                if let Some(slot) = overall_slot.or_else(|| slots.get(p.protocol.as_str()).copied())
                {
                    dl[slot] = dl[slot].saturating_add(p.download_speed);
                    ul[slot] = ul[slot].saturating_add(p.upload_speed);
                }
            }
            for slot in 0..protocols.len() {
                peak_dl[slot][bi] = peak_dl[slot][bi].max(dl[slot]);
                peak_ul[slot][bi] = peak_ul[slot][bi].max(ul[slot]);
            }
        }
    }

    let mut lines = Vec::new();
    let mut max_val = 1u64;
    for (slot, proto) in protocols.iter().enumerate() {
        for &metric in &metrics {
            let values = match metric {
                SpeedMetric::Download => peak_dl[slot].clone(),
                SpeedMetric::Upload => peak_ul[slot].clone(),
            };
            let peak = values.iter().copied().max().unwrap_or(0);
            if peak == 0 {
                continue;
            }
            max_val = max_val.max(peak);
            let dir_lbl = t.t(match metric {
                SpeedMetric::Download => "stats.down",
                SpeedMetric::Upload => "stats.up",
            });
            lines.push(SpeedLine {
                label: format!("{} {dir_lbl}", protocol_label(proto, t)),
                metric,
                color: color_for_protocol(proto, metric, color_order),
                values,
                peak,
            });
        }
    }
    (lines, max_val)
}

fn protocol_label(proto: &str, t: &I18n) -> String {
    match proto {
        "http" => "HTTP".to_string(),
        "torrent" => "BitTorrent".to_string(),
        "usenet" => "Usenet".to_string(),
        "ftp" => "FTP".to_string(),
        "ed2k" => "ED2K".to_string(),
        "m3u8" => "M3U8".to_string(),
        "media" => t.t("stats.protocol-media"),
        "adc" => "ADC".to_string(),
        "g2" => "G2".to_string(),
        "gnutella" => "Gnutella".to_string(),
        "unknown" => t.t("stats.protocol-unknown"),
        "other" => t.t("stats.protocol-other"),
        "overall" => t.t("stats.overall"),
        other => other.to_ascii_uppercase(),
    }
}

fn color_for_protocol(proto: &str, metric: SpeedMetric, order: &[String]) -> Hsla {
    if proto == "overall" {
        return match metric {
            SpeedMetric::Upload => rgb(0xfb923c).into(),
            SpeedMetric::Download => rgb(0x14b8a6).into(),
        };
    }
    if proto == "other" {
        return match metric {
            SpeedMetric::Upload => rgb(0x94a3b8).into(),
            SpeedMetric::Download => rgb(0x64748b).into(),
        };
    }
    let hue_deg = if let Some(idx) = order.iter().position(|p| p == proto) {
        (210.0 + (idx as f32 * 360.0) / (order.len().max(1) as f32)) % 360.0
    } else {
        let mut hash: u32 = 0;
        for ch in proto.chars() {
            hash = hash.wrapping_mul(31).wrapping_add(ch as u32);
        }
        (hash % 360) as f32
    };
    let lightness = match metric {
        SpeedMetric::Upload => 0.62,
        SpeedMetric::Download => 0.43,
    };
    hsla(hue_deg / 360.0, 0.72, lightness, 1.0)
}

#[cfg(test)]
mod tests {
    use risuko_engine::engine::stats::ProtocolSpeedPoint;

    use super::*;

    #[test]
    fn bucket_by_time_inserts_zero_gap_boundaries() {
        let pts = vec![
            SpeedPoint {
                minute: 1000,
                protocols: vec![ProtocolSpeedPoint {
                    protocol: "http".into(),
                    download_speed: 500,
                    upload_speed: 0,
                    received_bytes: 500,
                    samples: 1,
                }],
            },
            SpeedPoint {
                minute: 2000,
                protocols: vec![ProtocolSpeedPoint {
                    protocol: "http".into(),
                    download_speed: 900,
                    upload_speed: 0,
                    received_bytes: 900,
                    samples: 1,
                }],
            },
        ];
        let buckets = bucket_by_time(&pts, 1000, 60);
        assert_eq!(buckets.len(), 4);
        assert!(buckets[1].items.is_empty());
        assert!(buckets[2].items.is_empty());
    }

    #[test]
    fn localized_protocol_labels_match_pre_gpui() {
        let t = I18n::new("en-US");
        assert_eq!(protocol_label("http", &t), "HTTP");
        assert_eq!(protocol_label("torrent", &t), "BitTorrent");
        assert_eq!(protocol_label("ed2k", &t), "ED2K");
        assert_eq!(protocol_label("media", &t), t.t("stats.protocol-media"));
        assert_eq!(protocol_label("other", &t), t.t("stats.protocol-other"));
    }
}
