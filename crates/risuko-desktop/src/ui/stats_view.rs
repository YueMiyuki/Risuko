use std::cell::Cell;
use std::collections::BTreeMap;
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
    canvas, div, fill, point, px, relative, rgb, size, App, AppContext as _, Bounds, Context,
    Corners, Div, Entity, Hsla, InteractiveElement as _, IntoElement, MouseMoveEvent,
    ParentElement as _, PathBuilder, Pixels, Render, ShapedLine, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, TextRun, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::stats_timeline::{received_breakdown, ReceivedBreakdown, StatsPeriodBucket};
use risuko_core::utils::downsample::bucket_by_time;
use risuko_core::utils::format::{
    bytes_to_size, epoch_to_year_month, format_short_date_range, format_short_date_time,
};
use risuko_core::RisukoCore;
use risuko_engine::engine::stats::{
    DownloadStatsQuery, DownloadStatsView, ProtocolTotal, SpeedPoint,
};

use super::dialogs::date_time_picker::{ClearPolicy, DateTimePicker, PastPolicy};
use super::motion::{directional_icon, mo_enter, spinning_icon, EnterPreset};
use super::spacing::{gap, inset, page_inset};
use super::theme::{font_scale, sp, tabular_nums, RisukoPalette};
use super::toast;
use super::widgets::{
    card_box, chip_btn, field_box, page_header, segmented_tabs, status_banner, IconBtn, SegTabItem,
};
use crate::ui::paragraph::paragraph;

const TOP_PROTOCOL_COUNT: usize = 5;
const MAX_SPEED_POINTS: usize = 1000;
const SPEED_STEP_SECONDS: i64 = 60;
const SPEED_AXIS_STEPS: u64 = 3;
const RECEIVED_AXIS_STEPS: u64 = 2;
const SPEED_STAGE_MIN_HEIGHT: f32 = 120.0;
const SPEED_CARD_MAX_HEIGHT: f32 = 560.0;
const BREAKDOWN_MIN_HEIGHT: f32 = 168.0;
const RECEIVED_CHART_MIN_HEIGHT: f32 = 96.0;
const MAX_BAR_WIDTH: f32 = 24.0;
const CHART_PAD_TOP: f32 = 8.0;
const AXIS_FONT_SIZE: f32 = 10.5;
const AXIS_LINE_HEIGHT: f32 = 14.0;

const PROTOCOL_COLORS: [(&str, u32, u32); 9] = [
    ("http", 0x619eff, 0x619eff),
    ("torrent", 0xf47230, 0xe76624),
    ("ed2k", 0x00b894, 0x00a888),
    ("slsk", 0x3b82f6, 0x60a5fa),
    ("usenet", 0xf2a600, 0xd28e05),
    ("media", 0xee7fac, 0xe24d8b),
    ("ftp", 0x008a17, 0x0aac23),
    ("m3u8", 0x6a4ce2, 0x9887ef),
    ("adc", 0xec4647, 0xeb6263),
];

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

#[derive(Default)]
struct StatsSummary {
    total_received: u64,
    peak_dl: u64,
    peak_dl_at: Option<i64>,
    peak_ul: u64,
    peak_ul_at: Option<i64>,
    top_protocol: Option<(String, u64, u32)>,
}

#[derive(Default)]
struct PeakSeries {
    download: Vec<u64>,
    upload: Vec<u64>,
    download_total: u64,
    upload_total: u64,
}

impl PeakSeries {
    fn zeroed(buckets: usize) -> Self {
        Self {
            download: vec![0; buckets],
            upload: vec![0; buckets],
            ..Self::default()
        }
    }

    fn add(&mut self, bucket: usize, download: u64, upload: u64) {
        self.download[bucket] = self.download[bucket].max(download);
        self.upload[bucket] = self.upload[bucket].max(upload);
        self.download_total = self.download_total.saturating_add(download);
        self.upload_total = self.upload_total.saturating_add(upload);
    }

    fn values(&self, metric: SpeedMetric) -> &[u64] {
        match metric {
            SpeedMetric::Download => &self.download,
            SpeedMetric::Upload => &self.upload,
        }
    }

    fn total(&self, metric: SpeedMetric) -> u64 {
        match metric {
            SpeedMetric::Download => self.download_total,
            SpeedMetric::Upload => self.upload_total,
        }
    }
}

#[derive(Default)]
struct SpeedSeries {
    times: Vec<f64>,
    overall: PeakSeries,
    protocols: BTreeMap<String, PeakSeries>,
}

impl SpeedSeries {
    fn new(speed: &[SpeedPoint]) -> Self {
        let points: Vec<&SpeedPoint> = speed.iter().collect();
        let buckets = bucket_by_time(&points, MAX_SPEED_POINTS, SPEED_STEP_SECONDS as f64, |p| {
            p.minute as f64
        });
        let mut overall = PeakSeries::zeroed(buckets.len());
        let mut protocols = BTreeMap::<&str, PeakSeries>::new();
        for (bi, bucket) in buckets.iter().enumerate() {
            for point in &bucket.items {
                let (mut dl, mut ul) = (0u64, 0u64);
                for p in &point.protocols {
                    dl = dl.saturating_add(p.download_speed);
                    ul = ul.saturating_add(p.upload_speed);
                    protocols
                        .entry(&p.protocol)
                        .or_insert_with(|| PeakSeries::zeroed(buckets.len()))
                        .add(bi, p.download_speed, p.upload_speed);
                }
                overall.add(bi, dl, ul);
            }
        }
        Self {
            times: buckets.iter().map(|b| b.time).collect(),
            overall,
            protocols: protocols
                .into_iter()
                .map(|(name, series)| (name.to_string(), series))
                .collect(),
        }
    }
}

struct LoadedStats {
    speed: SpeedSeries,
    received: ReceivedBreakdown,
    summary: StatsSummary,
}

impl LoadedStats {
    fn new(view: DownloadStatsView, start: i64, end: i64) -> Self {
        let received = received_breakdown(&view, start, end);
        let summary = summarize_stats(&view.speed, &received.protocol_totals);
        Self {
            speed: SpeedSeries::new(&view.speed),
            received,
            summary,
        }
    }
}

fn percent_of(part: u64, total: u64) -> u32 {
    if total == 0 {
        return 0;
    }
    ((part as f64 / total as f64) * 100.0).round() as u32
}

fn summarize_stats(speed: &[SpeedPoint], totals: &[ProtocolTotal]) -> StatsSummary {
    let mut summary = StatsSummary {
        total_received: totals
            .iter()
            .map(|p| p.received_bytes)
            .fold(0u64, u64::saturating_add),
        ..StatsSummary::default()
    };
    for pt in speed {
        let dl = pt
            .protocols
            .iter()
            .map(|p| p.download_speed)
            .fold(0u64, u64::saturating_add);
        let ul = pt
            .protocols
            .iter()
            .map(|p| p.upload_speed)
            .fold(0u64, u64::saturating_add);
        if dl > summary.peak_dl {
            summary.peak_dl = dl;
            summary.peak_dl_at = Some(pt.minute);
        }
        if ul > summary.peak_ul {
            summary.peak_ul = ul;
            summary.peak_ul_at = Some(pt.minute);
        }
    }
    summary.top_protocol = totals
        .iter()
        .max_by_key(|p| p.received_bytes)
        .filter(|p| p.received_bytes > 0)
        .map(|p| {
            (
                p.protocol.clone(),
                p.received_bytes,
                percent_of(p.received_bytes, summary.total_received),
            )
        });
    summary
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
    stats: Option<LoadedStats>,
    error: Option<String>,
    loading: bool,
    reload_seq: u64,
    chart_bounds: Rc<Cell<Bounds<Pixels>>>,
    hover: Option<SpeedHoverState>,
}

impl StatsView {
    pub fn new(core: Arc<RisukoCore>, cx: &mut Context<Self>) -> Self {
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
        Self {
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
        }
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
            move |core| async move {
                let view = core.get_download_stats(query).await?;
                Ok(LoadedStats::new(view, start, end))
            },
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

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_preset {
            Some(idx) => self.apply_preset(idx, PRESETS[idx].1, window, cx),
            None => self.reload(window, cx),
        }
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
        let mut presets = h_flex().flex_row_dir(cx).items_center().gap(gap::BOUND);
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
                .on_click(cx.listener(|this, _, w, cx| this.refresh(w, cx)))
                .render(palette)
        };
        h_flex()
            .flex_row_dir(cx)
            .items_center()
            .gap(gap::PEER)
            .child(presets)
            .child(refresh)
    }

    fn render_range_bar(&self, one_row: bool, t: &I18n, palette: RisukoPalette, cx: &App) -> Div {
        let field = |picker: &Entity<DateTimePicker>, label: &str| {
            let slot = div().flex_grow(1.).flex_basis(px(200.)).min_w_0();
            if one_row {
                slot.child(picker.clone())
            } else {
                slot.child(field_box(t.t(label), picker.clone(), palette))
            }
        };
        h_flex()
            .flex_row_dir(cx)
            .w_full()
            .flex_shrink_0()
            .flex_wrap()
            .items_center()
            .gap(gap::PEER)
            .child(field(&self.start_picker, "stats.start"))
            .when(one_row, |el| {
                el.child(
                    Icon::new(directional_icon(IconName::ArrowRight, t.is_rtl()))
                        .size(px(13.))
                        .text_color(palette.text_3)
                        .flex_shrink_0(),
                )
            })
            .child(field(&self.end_picker, "stats.end"))
    }

    fn render_speed_controls(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let rtl = t.is_rtl();
        let split_tabs = div().w(px(168.)).child(segmented_tabs(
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
            .gap(gap::PEER)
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
        lines: Vec<SpeedLine>,
        speed_max: u64,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let bounds_ref = self.chart_bounds.clone();
        let move_bounds = self.chart_bounds.clone();
        let hover_idx = self.hover.as_ref().map(|h| h.bucket_index);
        let show_labels = self.show_tick_labels;
        let move_times = bucket_times.clone();
        let tooltip = self.hover.as_ref().and_then(|h| {
            render_speed_tooltip(h, &bucket_times, &lines, &self.chart_bounds, palette, cx)
        });
        let chart = SpeedChart {
            times: bucket_times,
            fill_areas: self.split_mode == SplitMode::Overall || lines.len() <= 2,
            lines,
            ticks: axis_ticks(speed_max, SPEED_AXIS_STEPS),
            hover_idx,
            show_labels,
            palette,
        };

        div()
            .id("stats-speed-stage")
            .relative()
            .w_full()
            .flex_grow(1.)
            .min_h(px(SPEED_STAGE_MIN_HEIGHT))
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                let plot = Plot::new(move_bounds.get(), show_labels, font_scale(cx));
                let (Some(&first), Some(&last)) = (move_times.first(), move_times.last()) else {
                    return;
                };
                let b = move_bounds.get();
                let local_x = f32::from(ev.position.x - b.origin.x);
                let local_y = f32::from(ev.position.y - b.origin.y);
                let ratio = f64::from(((local_x - plot.left) / plot.width()).clamp(0.0, 1.0));
                let idx = nearest_bucket_index(&move_times, first + ratio * (last - first));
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
                    move |bounds, _, _| bounds_ref.set(bounds),
                    move |bounds, _, window, cx| paint_speed_chart(&chart, bounds, window, cx),
                )
                .absolute()
                .inset_0(),
            )
            .when_some(tooltip, |el, tip| el.child(tip))
            .test_support()
    }

    fn render_speed_section(
        &self,
        visible_count: usize,
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let no_speed = SpeedSeries::default();
        let speed = self.stats.as_ref().map_or(&no_speed, |s| &s.speed);
        let (lines, speed_max) = build_speed_lines(
            speed,
            self.split_mode,
            self.series_mode,
            visible_count,
            t,
            palette,
        );
        let head = h_flex()
            .flex_row_dir(cx)
            .w_full()
            .flex_shrink_0()
            .flex_wrap()
            .justify_between()
            .items_center()
            .gap(gap::GROUP)
            .child(render_card_heading(
                IconName::Activity,
                t.t("stats.speed"),
                palette,
                cx,
            ))
            .child(self.render_speed_controls(t, palette, window, cx));

        let card = card_box(palette)
            .w_full()
            .flex_grow(1.)
            .flex_shrink_0()
            .max_h(px(SPEED_CARD_MAX_HEIGHT))
            .gap(gap::GROUP)
            .child(head);
        if self.loading && self.stats.is_none() {
            return card.child(render_loading_box(t.t("stats.loading"), palette, cx));
        }
        if lines.is_empty() {
            return card.child(render_empty_box(t.t("stats.speed-empty"), palette, cx));
        }

        let legend = render_speed_legend(&lines, palette, cx);
        card.child(self.render_speed_stage(speed.times.clone(), lines, speed_max, palette, cx))
            .child(legend)
    }

    fn render_breakdown_row(
        &self,
        visible_protos: &[String],
        wide: bool,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let received_card = render_received_card(
            self.stats.as_ref(),
            self.loading,
            visible_protos,
            t,
            palette,
            cx,
        );
        let protocol_card = render_protocol_card(
            ProtocolCardProps {
                stats: self.stats.as_ref(),
                loading: self.loading,
                expanded: self.expanded_protocols,
                visible_protos,
            },
            t,
            palette,
            cx,
        );
        if !wide {
            return v_flex()
                .w_full()
                .flex_shrink_0()
                .gap(gap::SECTION)
                .child(received_card)
                .child(protocol_card);
        }
        let half = |id: &'static str| div().id(id).flex().flex_col().flex_1().min_w_0();
        div()
            .flex()
            .flex_row_dir(cx)
            .w_full()
            .flex_shrink_0()
            .min_h(px(BREAKDOWN_MIN_HEIGHT))
            .gap(gap::SECTION)
            .child(
                half("stats-received-half")
                    .child(received_card)
                    .test_support(),
            )
            .child(half("stats-protocol-half").child(protocol_card))
    }
}

impl Render for StatsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let win_w = window.viewport_size().width;
        let wide = win_w >= px(820.);
        let visible_count = if self.expanded_protocols {
            usize::MAX
        } else {
            TOP_PROTOCOL_COUNT
        };
        let visible_protos: Vec<String> = self
            .stats
            .iter()
            .flat_map(|s| &s.received.protocol_totals)
            .take(visible_count)
            .map(|p| p.protocol.clone())
            .collect();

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
        let range = self.stats.as_ref().map_or_else(
            || "—".to_string(),
            |s| format_short_date_range(s.received.start, s.received.end),
        );
        let kpi_strip = render_kpi_strip(
            self.stats.as_ref().map(|s| &s.summary),
            range,
            win_w >= px(920.),
            &t,
            palette,
            cx,
        );
        let speed_section = self.render_speed_section(visible_count, &t, palette, window, cx);
        let breakdown_row = self.render_breakdown_row(&visible_protos, wide, &t, palette, cx);

        let body_inner = v_flex()
            .w_full()
            .flex_grow(1.)
            .max_w(px(960.))
            .mx_auto()
            .px(page_inset(win_w))
            .py(inset::CARD)
            .gap(gap::SECTION)
            .child(self.render_range_bar(wide, &t, palette, cx))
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

fn render_card_heading(icon: IconName, title: String, palette: RisukoPalette, cx: &App) -> Div {
    h_flex()
        .flex_row_dir(cx)
        .items_center()
        .gap(gap::PEER)
        .min_w_0()
        .child(
            Icon::new(icon)
                .size(px(15.))
                .text_color(palette.text_3)
                .flex_shrink_0(),
        )
        .child(
            div()
                .text_size(sp(13.5))
                .font_semibold()
                .text_color(palette.text_1)
                .truncate()
                .child(title),
        )
}

struct KpiSpec {
    icon: IconName,
    label: String,
    value: String,
    sub: String,
}

fn render_kpi(spec: KpiSpec, palette: RisukoPalette, cx: &App) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .px(inset::CARD)
        .py(inset::WELL)
        .gap(gap::BOUND)
        .child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::PEER)
                .child(
                    Icon::new(spec.icon)
                        .size(px(13.))
                        .text_color(palette.text_3)
                        .flex_shrink_0(),
                )
                .child(
                    div()
                        .text_size(sp(11.5))
                        .line_height(sp(16.))
                        .text_color(palette.text_2)
                        .truncate()
                        .child(spec.label),
                ),
        )
        .child(
            div()
                .text_size(sp(20.))
                .line_height(sp(28.))
                .font_semibold()
                .text_color(palette.text_1)
                .truncate()
                .child(spec.value),
        )
        .child(
            div()
                .text_size(sp(11.))
                .line_height(sp(16.))
                .text_color(palette.text_3)
                .child(spec.sub),
        )
}

fn render_kpi_strip(
    summary: Option<&StatsSummary>,
    range: String,
    one_row: bool,
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> impl IntoElement {
    let none = StatsSummary::default();
    let summary = summary.unwrap_or(&none);
    let when = |at: Option<i64>| at.map_or_else(|| "—".to_string(), format_short_date_time);
    let (top_value, top_sub) = match &summary.top_protocol {
        Some((proto, bytes, pct)) => (
            protocol_label(proto, t),
            format!("{} · {pct}%", bytes_to_size(*bytes)),
        ),
        None => ("—".to_string(), t.t("stats.empty")),
    };
    let received = KpiSpec {
        icon: IconName::Download,
        label: t.t("stats.received"),
        value: bytes_to_size(summary.total_received),
        sub: range,
    };
    let down = KpiSpec {
        icon: IconName::ArrowDown,
        label: format!("{} · {}", t.t("stats.speed"), t.t("stats.down")),
        value: format!("{}/s", bytes_to_size(summary.peak_dl)),
        sub: when(summary.peak_dl_at),
    };
    let up = KpiSpec {
        icon: IconName::ArrowUp,
        label: format!("{} · {}", t.t("stats.speed"), t.t("stats.up")),
        value: format!("{}/s", bytes_to_size(summary.peak_ul)),
        sub: when(summary.peak_ul_at),
    };
    let protocol = KpiSpec {
        icon: IconName::Network,
        label: t.t("stats.protocol"),
        value: top_value,
        sub: top_sub,
    };

    let divider = || div().w(px(1.)).flex_shrink_0().bg(palette.border);
    let row = || div().flex().flex_row_dir(cx).w_full();
    let first = row()
        .child(render_kpi(received, palette, cx))
        .child(divider())
        .child(render_kpi(down, palette, cx));
    let strip = card_box(palette).p_0().w_full();
    let strip = if one_row {
        strip.child(
            first
                .child(divider())
                .child(render_kpi(up, palette, cx))
                .child(divider())
                .child(render_kpi(protocol, palette, cx)),
        )
    } else {
        strip.child(first).child(
            row()
                .border_t_1()
                .border_color(palette.border)
                .child(render_kpi(up, palette, cx))
                .child(divider())
                .child(render_kpi(protocol, palette, cx)),
        )
    };
    strip.flex_shrink_0().id("stats-kpi-strip").test_support()
}

fn render_speed_legend(lines: &[SpeedLine], palette: RisukoPalette, cx: &App) -> Div {
    let mut legend = h_flex()
        .flex_row_dir(cx)
        .w_full()
        .flex_shrink_0()
        .flex_wrap()
        .gap_x(gap::SECTION)
        .gap_y(gap::BOUND);
    for line in lines {
        legend = legend.child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::PEER)
                .text_size(sp(11.5))
                .child(render_line_key(line))
                .child(div().text_color(palette.text_2).child(line.label.clone()))
                .child(
                    div()
                        .font_medium()
                        .text_color(palette.text_1)
                        .child(format!("{}/s", bytes_to_size(line.peak))),
                ),
        );
    }
    legend
}

fn render_line_key(line: &SpeedLine) -> Div {
    let key = h_flex().w(px(14.)).h(px(2.)).flex_shrink_0();
    match line.metric {
        SpeedMetric::Download => key.rounded_full().bg(line.color),
        SpeedMetric::Upload => key
            .justify_between()
            .child(div().w(px(6.)).h_full().bg(line.color))
            .child(div().w(px(6.)).h_full().bg(line.color)),
    }
}

struct ReceivedBar {
    label: String,
    total: u64,
    parts: Vec<(String, u64, Hsla)>,
}

fn received_bars(
    buckets: &[StatsPeriodBucket],
    visible_protos: &[String],
    t: &I18n,
    palette: RisukoPalette,
) -> Vec<ReceivedBar> {
    buckets
        .iter()
        .map(|bucket| {
            let mut parts = Vec::new();
            let mut shown = 0u64;
            for proto in visible_protos {
                let bytes = bucket
                    .protocols
                    .iter()
                    .find(|p| &p.protocol == proto)
                    .map_or(0, |p| p.received_bytes);
                if bytes > 0 {
                    shown = shown.saturating_add(bytes);
                    parts.push((proto.as_str(), bytes));
                }
            }
            let other = bucket.total.saturating_sub(shown);
            if other > 0 {
                parts.push(("other", other));
            }
            ReceivedBar {
                label: bucket.label.clone(),
                total: bucket.total,
                parts: parts
                    .into_iter()
                    .map(|(proto, bytes)| {
                        let color = color_for_protocol(proto, SpeedMetric::Download, palette);
                        (protocol_label(proto, t), bytes, color)
                    })
                    .collect(),
            }
        })
        .collect()
}

fn render_received_card(
    stats: Option<&LoadedStats>,
    loading: bool,
    visible_protos: &[String],
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let card = card_box(palette)
        .w_full()
        .flex_grow(1.)
        .gap(gap::GROUP)
        .child(render_card_heading(
            IconName::ChartColumn,
            t.t("stats.volume-chart-label"),
            palette,
            cx,
        ));
    let Some(stats) = stats else {
        return if loading {
            card.child(render_loading_box(t.t("stats.loading"), palette, cx))
        } else {
            card.child(render_empty_box(t.t("stats.empty"), palette, cx))
        };
    };
    if stats.summary.total_received == 0 {
        return card.child(render_empty_box(t.t("stats.empty"), palette, cx));
    }

    let bars = received_bars(&stats.received.buckets, visible_protos, t, palette);
    let scale = font_scale(cx);
    let mut hover_row = div()
        .absolute()
        .top_0()
        .right_0()
        .bottom(px(Plot::label_height(true, scale)))
        .left(px(Plot::label_width(true, scale)))
        .flex();
    for (idx, bar) in bars.iter().enumerate() {
        let slot = div()
            .id(SharedString::from(format!("stats-received-{idx}")))
            .flex_1()
            .min_w_0()
            .h_full();
        if bar.total == 0 {
            hover_row = hover_row.child(slot);
            continue;
        }
        let mut tip = format!("{} · {}", bar.label, bytes_to_size(bar.total));
        if bar.parts.len() > 1 {
            for (label, bytes, _) in &bar.parts {
                tip.push_str(&format!("\n{label} {}", bytes_to_size(*bytes)));
            }
        }
        let tip = SharedString::from(tip);
        hover_row = hover_row.child(
            slot.rounded(px(4.))
                .hover(|s| s.bg(palette.text_1.opacity(0.06)))
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .tooltip_show_delay(Duration::from_millis(120)),
        );
    }
    let ticks = axis_ticks(
        bars.iter().map(|b| b.total).max().unwrap_or(0),
        RECEIVED_AXIS_STEPS,
    );
    card.child(
        div()
            .relative()
            .w_full()
            .flex_grow(1.)
            .min_h(px(RECEIVED_CHART_MIN_HEIGHT))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        paint_received_bars(&bars, &ticks, bounds, palette, window, cx);
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(hover_row),
    )
}

struct ProtocolCardProps<'a> {
    stats: Option<&'a LoadedStats>,
    loading: bool,
    expanded: bool,
    visible_protos: &'a [String],
}

fn render_protocol_card(
    props: ProtocolCardProps<'_>,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<StatsView>,
) -> gpui_kit::AnyElement {
    let totals = props
        .stats
        .map_or(&[][..], |s| s.received.protocol_totals.as_slice());
    let total_received = props.stats.map_or(0, |s| s.summary.total_received);
    let extra_count = totals.len().saturating_sub(TOP_PROTOCOL_COUNT);
    let mut head = h_flex()
        .flex_row_dir(cx)
        .w_full()
        .justify_between()
        .items_center()
        .gap(gap::GROUP)
        .child(render_card_heading(
            IconName::Network,
            t.t("stats.protocol"),
            palette,
            cx,
        ));
    if extra_count > 0 {
        let lbl = if props.expanded {
            t.t("stats.collapse")
        } else {
            t.t_args("stats.expand", &[("count", &extra_count.to_string())])
        };
        head = head.child(
            div()
                .id("stats-expand-protos")
                .flex_shrink_0()
                .cursor_pointer()
                .text_size(sp(12.))
                .text_color(palette.text_2)
                .hover(|s| s.text_color(palette.text_1))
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
        .w_full()
        .flex_grow(1.)
        .gap(gap::GROUP)
        .child(head);
    if props.loading && props.stats.is_none() {
        return card
            .child(render_loading_box(t.t("stats.loading"), palette, cx))
            .test_support()
            .into_any_element();
    }
    if total_received == 0 {
        return card
            .child(render_empty_box(t.t("stats.empty"), palette, cx))
            .test_support()
            .into_any_element();
    }

    let mut items: Vec<(&str, u64)> = totals
        .iter()
        .filter(|p| p.received_bytes > 0 && props.visible_protos.contains(&p.protocol))
        .map(|p| (p.protocol.as_str(), p.received_bytes))
        .collect();
    let shown: u64 = items.iter().map(|(_, bytes)| bytes).sum();
    if total_received > shown {
        items.push(("other", total_received - shown));
    }

    let mut ribbon = h_flex()
        .w_full()
        .when(t.is_rtl(), |el| el.flex_row_reverse())
        .h(px(8.))
        .flex_shrink_0()
        .gap(px(2.));
    let last = items.len().saturating_sub(1);
    let mut list = v_flex().w_full().gap(gap::PEER);
    for (idx, (proto, bytes)) in items.into_iter().enumerate() {
        let color = color_for_protocol(proto, SpeedMetric::Download, palette);
        let (left_end, right_end) = if t.is_rtl() {
            (idx == last, idx == 0)
        } else {
            (idx == 0, idx == last)
        };
        ribbon = ribbon.child(
            div()
                .h_full()
                .min_w(px(2.))
                .flex_basis(relative(bytes as f32 / total_received as f32))
                .flex_shrink(1.)
                .when(left_end, |el| el.rounded_l(px(4.)))
                .when(right_end, |el| el.rounded_r(px(4.)))
                .bg(color),
        );
        list = list.child(render_protocol_row(
            protocol_label(proto, t),
            color,
            bytes,
            percent_of(bytes, total_received),
            palette,
            cx,
        ));
    }
    card.child(ribbon)
        .child(list)
        .test_support()
        .into_any_element()
}

fn render_protocol_row(
    label: String,
    color: Hsla,
    bytes: u64,
    pct: u32,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    h_flex()
        .flex_row_dir(cx)
        .w_full()
        .items_center()
        .gap(gap::PEER)
        .text_size(sp(12.))
        .line_height(sp(16.))
        .child(div().size(px(8.)).rounded_full().bg(color).flex_shrink_0())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(palette.text_1)
                .truncate()
                .child(label),
        )
        .child(
            div()
                .flex_shrink_0()
                .font_features(tabular_nums())
                .text_color(palette.text_3)
                .child(format!("{pct}%")),
        )
        .child(
            div()
                .w(sp(72.))
                .flex_shrink_0()
                .text_end(cx)
                .font_features(tabular_nums())
                .text_color(palette.text_2)
                .child(bytes_to_size(bytes)),
        )
}

fn render_note_box(palette: RisukoPalette, cx: &App) -> Div {
    h_flex()
        .flex_row_dir(cx)
        .w_full()
        .flex_grow(1.)
        .min_h(px(72.))
        .px(inset::CARD)
        .gap(gap::PEER)
        .items_center()
        .justify_center()
        .rounded(px(8.))
        .border_1()
        .border_dashed()
        .border_color(palette.border_strong)
        .text_size(sp(13.))
        .text_color(palette.text_3)
}

fn render_loading_box(msg: String, palette: RisukoPalette, cx: &App) -> Div {
    render_note_box(palette, cx)
        .child(spinning_icon(
            IconName::LoaderCircle,
            px(15.),
            palette.text_3,
            "stats-loading-spin",
            cx,
        ))
        .child(paragraph(msg))
}

fn render_empty_box(msg: String, palette: RisukoPalette, cx: &App) -> Div {
    render_note_box(palette, cx).child(paragraph(msg))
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
    let stage_h = f32::from(b.size.height);
    let tip_w = 216.0_f32;
    let left = if hover.cursor_x + tip_w + 18.0 <= stage_w {
        hover.cursor_x + 12.0
    } else {
        (hover.cursor_x - tip_w - 12.0).max(8.0)
    };
    let est_h = (34.0 + rows.len() as f32 * 21.0).min(stage_h - 16.0);
    let top = (hover.cursor_y + 10.0).min((stage_h - est_h - 8.0).max(8.0));

    let mut box_el = v_flex()
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(tip_w))
        .p(inset::WELL)
        .gap(gap::BOUND)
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
                .gap(gap::PEER)
                .text_size(sp(11.5))
                .child(
                    h_flex()
                        .flex_row_dir(cx)
                        .items_center()
                        .gap(gap::PEER)
                        .min_w_0()
                        .child(render_line_key(line))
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

#[derive(Clone, Copy)]
struct Plot {
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
}

impl Plot {
    fn label_width(show_labels: bool, scale: f32) -> f32 {
        if show_labels {
            68.0 * scale
        } else {
            0.0
        }
    }

    fn label_height(show_labels: bool, scale: f32) -> f32 {
        if show_labels {
            22.0 * scale
        } else {
            4.0
        }
    }

    fn new(bounds: Bounds<Pixels>, show_labels: bool, scale: f32) -> Self {
        let left = Self::label_width(show_labels, scale);
        let bottom = f32::from(bounds.size.height) - Self::label_height(show_labels, scale);
        Self {
            left,
            right: f32::from(bounds.size.width).max(left + 1.0),
            top: CHART_PAD_TOP,
            bottom: bottom.max(CHART_PAD_TOP + 1.0),
        }
    }

    fn width(self) -> f32 {
        self.right - self.left
    }

    fn label_top(self, cx: &App) -> f32 {
        self.bottom + 8.0 * font_scale(cx)
    }

    fn y_for(self, value: u64, axis_max: u64) -> f32 {
        let frac = (value as f32 / axis_max.max(1) as f32).clamp(0.0, 1.0);
        self.bottom - frac * (self.bottom - self.top)
    }
}

#[derive(Debug, PartialEq)]
struct AxisTick {
    value: u64,
    label: String,
}

fn axis_ticks(max: u64, steps: u64) -> Vec<AxisTick> {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    const NICE: [f64; 8] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0];
    let mut unit = 0;
    let mut scale = 1u64;
    let mut raw = max as f64 / steps.max(1) as f64;
    while raw >= 512.0 && unit + 1 < UNITS.len() {
        raw /= 1024.0;
        scale *= 1024;
        unit += 1;
    }
    let raw = raw.max(1.0);
    let magnitude = 10f64.powf(raw.log10().floor());
    let step = NICE
        .iter()
        .map(|n| n * magnitude)
        .find(|step| *step >= raw)
        .unwrap_or(raw)
        .round() as u64;
    (0..=steps)
        .map(|i| AxisTick {
            value: (step * i).saturating_mul(scale),
            label: format!("{} {}", step * i, UNITS[unit]),
        })
        .collect()
}

fn shape_axis_label(text: String, color: Hsla, window: &mut Window, cx: &App) -> ShapedLine {
    let run = TextRun {
        len: text.len(),
        font: window.text_style().font(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(
        SharedString::from(text),
        px(AXIS_FONT_SIZE * font_scale(cx)),
        &[run],
        None,
    )
}

fn paint_axis_label(
    label: &ShapedLine,
    bounds: Bounds<Pixels>,
    x: f32,
    y: f32,
    window: &mut Window,
    cx: &mut App,
) {
    let _ = label.paint(
        bounds.origin + point(px(x), px(y)),
        px(AXIS_LINE_HEIGHT * font_scale(cx)),
        gpui_kit::TextAlign::Left,
        None,
        window,
        cx,
    );
}

fn paint_value_axis(
    ticks: &[AxisTick],
    suffix: Option<&str>,
    plot: Plot,
    bounds: Bounds<Pixels>,
    palette: RisukoPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let axis_max = ticks.last().map_or(1, |tick| tick.value);
    for tick in ticks {
        let y = plot.y_for(tick.value, axis_max);
        let color = if tick.value == 0 {
            palette.border_strong
        } else {
            palette.border
        };
        window.paint_quad(fill(
            Bounds::new(
                bounds.origin + point(px(plot.left), px(y)),
                size(px(plot.width()), px(1.0)),
            ),
            color,
        ));
        if let Some(suffix) = suffix {
            let label = shape_axis_label(
                format!("{}{suffix}", tick.label),
                palette.text_3,
                window,
                cx,
            );
            let half_line = AXIS_LINE_HEIGHT * font_scale(cx) / 2.0;
            paint_axis_label(&label, bounds, 0.0, y - half_line, window, cx);
        }
    }
}

fn paint_time_axis(
    labels: impl DoubleEndedIterator<Item = (f32, String)>,
    plot: Plot,
    bounds: Bounds<Pixels>,
    palette: RisukoPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let y = plot.label_top(cx);
    let mut free_until = f32::INFINITY;
    for (center, text) in labels.rev() {
        let label = shape_axis_label(text, palette.text_3, window, cx);
        let width = f32::from(label.width);
        let x = (center - width / 2.0).clamp(plot.left, (plot.right - width).max(plot.left));
        if x + width > free_until {
            continue;
        }
        free_until = x - 16.0;
        paint_axis_label(&label, bounds, x, y, window, cx);
    }
}

fn paint_received_bars(
    bars: &[ReceivedBar],
    ticks: &[AxisTick],
    bounds: Bounds<Pixels>,
    palette: RisukoPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let plot = Plot::new(bounds, true, font_scale(cx));
    paint_value_axis(ticks, Some(""), plot, bounds, palette, window, cx);
    let axis_max = ticks.last().map_or(1, |tick| tick.value);
    let slot = plot.width() / bars.len().max(1) as f32;
    let center = |idx: usize| plot.left + slot * (idx as f32 + 0.5);
    let bar_w = (slot * 0.64).min(slot - 2.0).clamp(1.0, MAX_BAR_WIDTH);
    for (idx, bar) in bars.iter().enumerate() {
        let mut below = 0u64;
        for (part_idx, (_, bytes, color)) in bar.parts.iter().enumerate() {
            let base = plot.y_for(below, axis_max);
            below = below.saturating_add(*bytes);
            let is_top = part_idx + 1 == bar.parts.len();
            let top = plot.y_for(below, axis_max).min(base - 1.0);
            let gap = if is_top || base - top < 4.0 { 0.0 } else { 2.0 };
            let radius = if is_top {
                px((bar_w / 2.0).min(4.0).min(base - top))
            } else {
                px(0.0)
            };
            let quad = fill(
                Bounds::new(
                    bounds.origin + point(px(center(idx) - bar_w / 2.0), px(top + gap)),
                    size(px(bar_w), px(base - top - gap)),
                ),
                *color,
            );
            window.paint_quad(quad.corner_radii(Corners {
                top_left: radius,
                top_right: radius,
                bottom_left: px(0.0),
                bottom_right: px(0.0),
            }));
        }
    }
    let labels: Vec<ShapedLine> = bars
        .iter()
        .map(|bar| shape_axis_label(bar.label.clone(), palette.text_3, window, cx))
        .collect();
    let widest = labels
        .iter()
        .map(|l| f32::from(l.width))
        .fold(0.0, f32::max);
    let stride = ((widest + 16.0) / slot).ceil().max(1.0) as usize;
    for (idx, label) in labels.iter().enumerate().step_by(stride) {
        let width = f32::from(label.width);
        let x = center(idx) - width / 2.0;
        if x + width <= plot.right + 4.0 {
            paint_axis_label(label, bounds, x, plot.label_top(cx), window, cx);
        }
    }
}

struct SpeedChart {
    times: Vec<f64>,
    lines: Vec<SpeedLine>,
    ticks: Vec<AxisTick>,
    hover_idx: Option<usize>,
    show_labels: bool,
    fill_areas: bool,
    palette: RisukoPalette,
}

fn paint_speed_chart(
    chart: &SpeedChart,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let plot = Plot::new(bounds, chart.show_labels, font_scale(cx));
    let suffix = chart.show_labels.then_some("/s");
    paint_value_axis(
        &chart.ticks,
        suffix,
        plot,
        bounds,
        chart.palette,
        window,
        cx,
    );

    let (Some(&first), Some(&last)) = (chart.times.first(), chart.times.last()) else {
        return;
    };
    let span = last - first;
    let axis_max = chart.ticks.last().map_or(1, |tick| tick.value);
    let x_for = |t: f64| -> f32 {
        if span > 0.0 {
            plot.left + (((t - first) / span) as f32) * plot.width()
        } else {
            plot.left
        }
    };
    let y_for = |v: u64| plot.y_for(v, axis_max);

    if chart.show_labels {
        let tick_times: Vec<f64> = if chart.times.len() < 4 {
            chart.times.clone()
        } else {
            (0..4)
                .map(|s| first + span * (f64::from(s) / 3.0))
                .collect()
        };
        let labels = tick_times
            .into_iter()
            .map(|t| (x_for(t), format_short_date_time(t.round() as i64)));
        paint_time_axis(labels, plot, bounds, chart.palette, window, cx);
    }

    for line in &chart.lines {
        paint_speed_series(
            bounds,
            &chart.times,
            line,
            plot.bottom,
            chart.fill_areas && line.metric == SpeedMetric::Download,
            &x_for,
            &y_for,
            window,
        );
    }

    if let Some(idx) = chart.hover_idx {
        paint_speed_hover(chart, idx, plot, bounds, &x_for, &y_for, window);
    }
}

fn paint_speed_hover(
    chart: &SpeedChart,
    idx: usize,
    plot: Plot,
    bounds: Bounds<Pixels>,
    x_for: &impl Fn(f64) -> f32,
    y_for: &impl Fn(u64) -> f32,
    window: &mut Window,
) {
    let Some(&t_val) = chart.times.get(idx) else {
        return;
    };
    let hx = x_for(t_val);
    window.paint_quad(fill(
        Bounds::new(
            bounds.origin + point(px(hx), px(plot.top)),
            size(px(1.0), px(plot.bottom - plot.top)),
        ),
        chart.palette.text_3.opacity(0.6),
    ));
    for line in &chart.lines {
        let hy = y_for(line.values.get(idx).copied().unwrap_or(0));
        for (radius, color) in [(6.0, chart.palette.surface_1), (4.0, line.color)] {
            let dot = fill(
                Bounds::new(
                    bounds.origin + point(px(hx - radius), px(hy - radius)),
                    size(px(radius * 2.0), px(radius * 2.0)),
                ),
                color,
            );
            window.paint_quad(dot.corner_radii(Corners::all(px(radius))));
        }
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

fn most_active_protocols<'a>(
    series: &'a SpeedSeries,
    metrics: &[SpeedMetric],
    count: usize,
) -> Vec<(&'a str, &'a PeakSeries)> {
    let mut ranked: Vec<(&str, &PeakSeries, u64)> = series
        .protocols
        .iter()
        .map(|(protocol, peaks)| {
            let total = metrics.iter().fold(0u64, |total, &metric| {
                total.saturating_add(peaks.total(metric))
            });
            (protocol.as_str(), peaks, total)
        })
        .filter(|(_, _, total)| *total > 0)
        .collect();
    ranked.sort_by_key(|(_, _, total)| std::cmp::Reverse(*total));
    ranked
        .into_iter()
        .take(count)
        .map(|(protocol, peaks, _)| (protocol, peaks))
        .collect()
}

fn build_speed_lines(
    series: &SpeedSeries,
    split_mode: SplitMode,
    series_mode: SeriesMode,
    visible_count: usize,
    t: &I18n,
    palette: RisukoPalette,
) -> (Vec<SpeedLine>, u64) {
    if series.times.is_empty() {
        return (Vec::new(), 1);
    }
    let metrics: Vec<SpeedMetric> = match series_mode {
        SeriesMode::Download => vec![SpeedMetric::Download],
        SeriesMode::Upload => vec![SpeedMetric::Upload],
        SeriesMode::Both => vec![SpeedMetric::Download, SpeedMetric::Upload],
    };
    let protocols = match split_mode {
        SplitMode::Overall => vec![("overall", &series.overall)],
        SplitMode::Protocol => most_active_protocols(series, &metrics, visible_count),
    };

    let mut lines = Vec::new();
    let mut max_val = 1u64;
    for (proto, peaks) in protocols {
        for &metric in &metrics {
            let values = peaks.values(metric).to_vec();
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
                label: match split_mode {
                    SplitMode::Overall => dir_lbl,
                    SplitMode::Protocol => format!("{} {dir_lbl}", protocol_label(proto, t)),
                },
                metric,
                color: color_for_protocol(proto, metric, palette),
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
        "slsk" => "Soulseek".to_string(),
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

fn color_for_protocol(proto: &str, metric: SpeedMetric, palette: RisukoPalette) -> Hsla {
    if proto == "overall" {
        return match metric {
            SpeedMetric::Upload => palette.chart_upload,
            SpeedMetric::Download => palette.chart_download,
        };
    }
    let known = PROTOCOL_COLORS.iter().find(|(name, _, _)| *name == proto);
    let color = match known {
        Some((_, _, dark)) if palette.is_dark => rgb(*dark).into(),
        Some((_, light, _)) => rgb(*light).into(),
        None if proto == "gnutella" => palette.chart_other_upload,
        None => palette.chart_other_download,
    };
    match metric {
        SpeedMetric::Upload => color.opacity(0.7),
        SpeedMetric::Download => color,
    }
}

#[cfg(test)]
mod tests {
    use risuko_engine::engine::stats::ProtocolSpeedPoint;

    use super::*;

    #[test]
    fn localized_protocol_labels_match_pre_gpui() {
        let t = I18n::new("en-US");
        assert_eq!(protocol_label("http", &t), "HTTP");
        assert_eq!(protocol_label("torrent", &t), "BitTorrent");
        assert_eq!(protocol_label("ed2k", &t), "ED2K");
        assert_eq!(protocol_label("media", &t), t.t("stats.protocol-media"));
        assert_eq!(protocol_label("other", &t), t.t("stats.protocol-other"));
    }

    #[gpui_kit::test]
    fn stats_are_queried_up_to_now_once_the_page_is_opened(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().expect("tempdir");
        let core = RisukoCore::boot_with_paths(
            risuko_core::paths::AppPaths::with_root(dir.path().to_path_buf()),
            false,
        )
        .expect("boot core");
        let (view, cx) = cx.add_window_view(|_, cx| StatsView::new(core, cx));
        view.read_with(cx, |v, _| {
            assert!(!v.loading);
            assert_eq!(v.reload_seq, 0);
        });
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.end_at -= 3600;
                v.refresh(window, cx);
                assert!(v.loading);
                assert!(v.end_at > now_secs() - 60);
            });
        });
    }

    #[test]
    fn loaded_speed_series_keeps_bucketed_peaks_and_protocol_totals() {
        let sample = |protocol: &str, download_speed, upload_speed| ProtocolSpeedPoint {
            protocol: protocol.to_string(),
            download_speed,
            upload_speed,
            received_bytes: 0,
            samples: 1,
        };
        let point = |minute: i64, protocols| SpeedPoint { minute, protocols };
        let speed: Vec<SpeedPoint> = (0..5000)
            .map(|i| {
                point(
                    i * 60,
                    vec![sample("ftp", 2, 1), sample("http", i as u64, 3)],
                )
            })
            .collect();
        let series = SpeedSeries::new(&speed);
        assert_eq!(series.times.len(), MAX_SPEED_POINTS);
        assert_eq!(series.overall.download[0], 4 + 2);
        assert_eq!(series.overall.upload[0], 4);
        assert_eq!(series.protocols["ftp"].download[999], 2);
        assert_eq!(series.protocols["http"].download[999], 4999);
        assert_eq!(series.protocols["http"].download_total, 4999 * 5000 / 2);
        assert_eq!(series.protocols["ftp"].upload_total, 5000);

        let apart = [
            point(0, vec![sample("http", 7, 0)]),
            point(6000, vec![sample("ftp", 9, 0)]),
        ];
        let series = SpeedSeries::new(&apart);
        assert_eq!(series.times, [0.0, 60.0, 5940.0, 6000.0]);
        assert_eq!(series.overall.download, [7, 0, 0, 9]);
        assert_eq!(series.protocols["ftp"].download, [0, 0, 0, 9]);
    }

    #[test]
    fn protocol_speed_lines_follow_the_selected_direction() {
        let sample = |protocol: &str, download_speed, upload_speed| ProtocolSpeedPoint {
            protocol: protocol.to_string(),
            download_speed,
            upload_speed,
            received_bytes: download_speed,
            samples: 1,
        };
        let series = SpeedSeries::new(&[SpeedPoint {
            minute: 0,
            protocols: vec![
                sample("http", 60, 0),
                sample("ftp", 50, 0),
                sample("usenet", 40, 0),
                sample("media", 30, 0),
                sample("ed2k", 20, 0),
                sample("torrent", 0, 10),
            ],
        }]);
        let t = I18n::new("en-US");
        let labels = |mode| -> Vec<String> {
            let palette = RisukoPalette::dark();
            let (lines, _) = build_speed_lines(
                &series,
                SplitMode::Protocol,
                mode,
                TOP_PROTOCOL_COUNT,
                &t,
                palette,
            );
            lines.into_iter().map(|line| line.label).collect()
        };
        assert_eq!(labels(SeriesMode::Upload), ["BitTorrent Up"]);
        let down = labels(SeriesMode::Download);
        assert_eq!(down.len(), TOP_PROTOCOL_COUNT);
        assert_eq!(down[0], "HTTP Down");
    }

    #[test]
    fn axis_ticks_are_round_and_cover_the_peak() {
        let labels = |max: u64, steps: u64| -> Vec<String> {
            axis_ticks(max, steps)
                .into_iter()
                .map(|t| t.label)
                .collect()
        };
        let mb = 1024 * 1024;
        assert_eq!(labels(28_626_125, 3), ["0 MB", "10 MB", "20 MB", "30 MB"]);
        assert_eq!(labels(1_980 * mb, 2), ["0 GB", "1 GB", "2 GB"]);
        assert_eq!(labels(0, 2), ["0 B", "1 B", "2 B"]);
        for max in [1, 700, 5_000, 90 * mb, 511 * 3 * mb, 3 << 40] {
            let top = axis_ticks(max, 3).pop().map_or(0, |t| t.value);
            assert!(top >= max && top <= max.max(1) * 3, "max={max}, top={top}");
        }
    }
}
