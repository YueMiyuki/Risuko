use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    canvas, div, point, px, rgb, Context, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, PathBuilder, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window,
};
use risuko_core::engine::stats::{DownloadStatsQuery, DownloadStatsView};
use risuko_core::utils::downsample::bucket_by_time;
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use super::motion::{mo_enter, segmented_pill_overlay, EnterPreset};
use super::run_on_core;
use super::theme::RisukoPalette;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatsRange {
    Day,
    Week,
    Month,
    SixMonths,
    Year,
}

impl StatsRange {
    fn key(self) -> &'static str {
        match self {
            Self::Day => "stats.preset-1d",
            Self::Week => "stats.preset-7d",
            Self::Month => "stats.preset-30d",
            Self::SixMonths => "stats.preset-6mo",
            Self::Year => "stats.preset-1yr",
        }
    }

    fn minutes(self) -> i64 {
        match self {
            Self::Day => 24 * 60,
            Self::Week => 7 * 24 * 60,
            Self::Month => 30 * 24 * 60,
            Self::SixMonths => 180 * 24 * 60,
            Self::Year => 365 * 24 * 60,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpeedDir {
    Down,
    Up,
    Both,
}

fn protocol_color(proto: &str) -> Hsla {
    match proto.to_ascii_lowercase().as_str() {
        "http" | "https" => rgb(0x619eff).into(),
        "bt" | "bittorrent" => rgb(0xa78bfa).into(),
        "ed2k" => rgb(0xf59e0b).into(),
        "ftp" | "sftp" => rgb(0x14b8a6).into(),
        "usenet" | "nzb" => rgb(0xec4899).into(),
        "media" | "hls" => rgb(0x22c55e).into(),
        _ => rgb(0x94a3b8).into(),
    }
}

pub struct StatsView {
    core: Arc<RisukoCore>,
    range: StatsRange,
    speed_dir: SpeedDir,
    protocol_filter: Option<String>,
    view: Option<DownloadStatsView>,
    loading: bool,
}

impl StatsView {
    pub fn new(core: Arc<RisukoCore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut s = Self {
            core,
            range: StatsRange::Month,
            speed_dir: SpeedDir::Both,
            protocol_filter: None,
            view: None,
            loading: false,
        };
        s.reload(window, cx);
        s
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        cx.notify();
        let now_min = (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            / 60) as i64;
        let query = DownloadStatsQuery {
            start: now_min.saturating_sub(self.range.minutes()),
            end: now_min,
            start_month: "2020-01".to_string(),
            end_month: "2099-12".to_string(),
        };
        let rx = run_on_core(&self.core, |core| async move {
            core.get_download_stats(query).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update(cx, |v, cx| {
                if let Ok(Ok(data)) = res {
                    v.view = Some(data);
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

        let ranges = [
            StatsRange::Day,
            StatsRange::Week,
            StatsRange::Month,
            StatsRange::SixMonths,
            StatsRange::Year,
        ];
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
                    .child(t.t(r.key())),
            );
        }
        let range_bar = h_flex()
            .p(px(2.))
            .rounded(px(7.))
            .bg(palette.surface_2)
            .child(range_inner);

        let total_received: u64 = self
            .view
            .as_ref()
            .map(|d| d.protocol_totals.iter().map(|p| p.received_bytes).sum())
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
                        .child(Icon::new(IconName::RefreshCw).size(px(13.))),
                ),
            );

        let mut body_inner = v_flex()
            .w_full()
            .max_w(px(880.))
            .mx_auto()
            .px(px(36.))
            .py(px(20.))
            .gap(px(24.));

        if let Some(data) = &self.view {
            let max_month = data
                .monthly
                .iter()
                .map(|m| m.total)
                .max()
                .unwrap_or(1)
                .max(1);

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

            let mut monthly_bars = v_flex().gap(px(8.));
            let mut monthly_table = v_flex()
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
                        .child(div().w(px(110.)).child(t.t("stats.month")))
                        .child(div().flex_1().child(t.t("stats.protocol")))
                        .child(div().w(px(110.)).child(t.t("stats.received"))),
                );

            if data.monthly.is_empty() {
                monthly_bars = monthly_bars.child(
                    div()
                        .py(px(24.))
                        .text_size(px(12.5))
                        .text_color(palette.text_3)
                        .child(t.t("stats.empty")),
                );
            } else {
                for m in data.monthly.iter().rev().take(12) {
                    let mut segs = h_flex()
                        .flex_1()
                        .h(px(14.))
                        .rounded(px(4.))
                        .bg(palette.surface_2)
                        .overflow_hidden();
                    for mp in &m.protocols {
                        if self
                            .protocol_filter
                            .as_deref()
                            .is_some_and(|f| f != mp.protocol)
                        {
                            continue;
                        }
                        let frac = (mp.received_bytes as f32 / max_month as f32).clamp(0.0, 1.0);
                        if frac > 0.002 {
                            segs = segs.child(
                                div()
                                    .h_full()
                                    .w(gpui_kit::relative(frac))
                                    .bg(protocol_color(&mp.protocol)),
                            );
                        }
                        monthly_table = monthly_table.child(
                            h_flex()
                                .px(px(12.))
                                .py(px(6.))
                                .border_b_1()
                                .border_color(palette.border)
                                .text_size(px(12.))
                                .child(
                                    div()
                                        .w(px(110.))
                                        .text_color(palette.text_2)
                                        .child(m.month.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .text_color(palette.text_1)
                                        .child(mp.protocol.clone()),
                                )
                                .child(
                                    div()
                                        .w(px(110.))
                                        .text_color(palette.text_2)
                                        .child(bytes_to_size(mp.received_bytes)),
                                ),
                        );
                    }
                    monthly_bars = monthly_bars.child(
                        h_flex()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .w(px(74.))
                                    .text_size(px(11.5))
                                    .text_color(palette.text_2)
                                    .child(m.month.clone()),
                            )
                            .child(segs)
                            .child(
                                div()
                                    .w(px(76.))
                                    .text_size(px(11.5))
                                    .text_color(palette.text_3)
                                    .child(bytes_to_size(m.total)),
                            ),
                    );
                }
            }

            let proto_flt = self.protocol_filter.as_deref();
            let raw_pts: Vec<(f64, f64, f64)> = data
                .speed
                .iter()
                .map(|pt| {
                    let (dl, ul) = pt
                        .protocols
                        .iter()
                        .filter(|p| proto_flt.is_none_or(|f| f == p.protocol))
                        .fold((0u64, 0u64), |(d, u), p| {
                            (
                                d.saturating_add(p.download_speed),
                                u.saturating_add(p.upload_speed),
                            )
                        });
                    (pt.minute as f64 * 60.0, dl as f64, ul as f64)
                })
                .collect();
            let buckets = bucket_by_time(&raw_pts, 120, 180.0, |p| p.0);
            let sampled: Vec<(f64, f64)> = buckets
                .into_iter()
                .map(|b| {
                    let n = b.items.len().max(1) as f64;
                    let dl = b.items.iter().map(|i| i.1).sum::<f64>() / n;
                    let ul = b.items.iter().map(|i| i.2).sum::<f64>() / n;
                    (dl, ul)
                })
                .collect();
            let max_s = sampled
                .iter()
                .map(|p| p.0.max(p.1))
                .fold(1024.0_f64, f64::max);
            let dir_mode = self.speed_dir;
            let grid_col = palette.border;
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
                .rounded(px(10.))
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
                                        .child(format!("{}/s", bytes_to_size(max_s as u64))),
                                ),
                        )
                        .child(dir_bar),
                )
                .child(if sampled.len() < 2 {
                    div()
                        .h(px(220.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.5))
                        .text_color(palette.text_3)
                        .child(t.t("stats.speed-empty"))
                } else {
                    div().w_full().h(px(300.)).child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                let w = f32::from(bounds.size.width).max(1.0);
                                let h = f32::from(bounds.size.height).max(1.0);
                                for step in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
                                    let y = bounds.origin.y + px(h * step);
                                    let mut grid =
                                        PathBuilder::stroke(px(1.)).dash_array(&[px(4.), px(3.)]);
                                    grid.move_to(point(bounds.origin.x, y));
                                    grid.line_to(point(bounds.origin.x + px(w), y));
                                    if let Ok(path) = grid.build() {
                                        window.paint_path(path, grid_col);
                                    }
                                }
                                let denom = (sampled.len() - 1) as f32;
                                if matches!(dir_mode, SpeedDir::Down | SpeedDir::Both) {
                                    let mut pb = PathBuilder::stroke(px(2.));
                                    for (i, &(dl, _)) in sampled.iter().enumerate() {
                                        let x = bounds.origin.x + px(w * (i as f32 / denom));
                                        let y = bounds.origin.y
                                            + px(h
                                                - ((dl / max_s) as f32).clamp(0.0, 1.0)
                                                    * (h - 8.0)
                                                - 4.0);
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
                                    for (i, &(_, ul)) in sampled.iter().enumerate() {
                                        let x = bounds.origin.x + px(w * (i as f32 / denom));
                                        let y = bounds.origin.y
                                            + px(h
                                                - ((ul / max_s) as f32).clamp(0.0, 1.0)
                                                    * (h - 8.0)
                                                - 4.0);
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
                            },
                        )
                        .size_full(),
                    )
                });

            body_inner = body_inner
                .child(legend)
                .child(
                    v_flex()
                        .p(px(16.))
                        .rounded(px(10.))
                        .bg(palette.surface_1)
                        .border_1()
                        .border_color(palette.border)
                        .gap(px(12.))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_semibold()
                                .text_color(palette.text_1)
                                .child(t.t("stats.monthly-chart-label")),
                        )
                        .child(monthly_bars),
                )
                .when(!data.monthly.is_empty(), |col| col.child(monthly_table))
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
