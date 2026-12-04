use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::{
    div, px, rgb, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::engine::stats::{DownloadStatsQuery, DownloadStatsView};
use risuko_core::utils::downsample::bucket_by_time;
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use super::run_on_core;
use super::theme::RisukoPalette;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatsRange {
    Day,
    Week,
    Month,
    Quarter,
    All,
}

impl StatsRange {
    fn label(self) -> &'static str {
        match self {
            Self::Day => "24h",
            Self::Week => "7d",
            Self::Month => "30d",
            Self::Quarter => "90d",
            Self::All => "All",
        }
    }

    fn minutes(self) -> i64 {
        match self {
            Self::Day => 24 * 60,
            Self::Week => 7 * 24 * 60,
            Self::Month => 30 * 24 * 60,
            Self::Quarter => 90 * 24 * 60,
            Self::All => 365 * 24 * 60,
        }
    }
}

pub struct StatsView {
    core: Arc<RisukoCore>,
    range: StatsRange,
    protocol_filter: Option<String>,
    view: Option<DownloadStatsView>,
    loading: bool,
}

impl StatsView {
    pub fn new(core: Arc<RisukoCore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut s = Self {
            core,
            range: StatsRange::Month,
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();

        let ranges = [
            StatsRange::Day,
            StatsRange::Week,
            StatsRange::Month,
            StatsRange::Quarter,
            StatsRange::All,
        ];
        let mut range_bar = h_flex().gap_1();
        for r in ranges {
            let active = self.range == r;
            range_bar = range_bar.child(
                div()
                    .id(SharedString::from(format!("stats-range-{r:?}")))
                    .px_2p5()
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
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.range = r;
                        this.reload(window, cx);
                    }))
                    .child(r.label()),
            );
        }

        let mut content = v_flex().gap_4();
        if let Some(data) = &self.view {
            let proto_flt = self.protocol_filter.as_deref();
            let total_dl: u64 = data
                .protocol_totals
                .iter()
                .filter(|p| proto_flt.is_none_or(|f| f == p.protocol))
                .map(|p| p.received_bytes)
                .sum();

            let mut peak_dl = 0u64;
            let mut sum_dl = 0u64;
            let mut active_mins = 0u64;
            let mut raw_pts = Vec::with_capacity(data.speed.len());

            for pt in &data.speed {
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
                if dl > 0 || ul > 0 {
                    active_mins += 1;
                    sum_dl = sum_dl.saturating_add(dl);
                    peak_dl = peak_dl.max(dl);
                }
                raw_pts.push((pt.minute as f64 * 60.0, dl as f64, ul as f64));
            }
            let avg_dl = sum_dl.checked_div(active_mins).unwrap_or(0);

            let mut proto_chips = h_flex().gap_1p5().flex_wrap();
            let all_active = self.protocol_filter.is_none();
            proto_chips = proto_chips.child(
                div()
                    .id("stats-proto-all")
                    .px_2p5()
                    .py_1()
                    .rounded_full()
                    .cursor_pointer()
                    .text_xs()
                    .bg(if all_active {
                        palette.primary
                    } else {
                        palette.surface_2
                    })
                    .text_color(if all_active {
                        gpui_kit::white()
                    } else {
                        palette.text_1
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.protocol_filter = None;
                        cx.notify();
                    }))
                    .child("All Protocols"),
            );
            for p in &data.protocol_totals {
                let name = p.protocol.clone();
                let active = self.protocol_filter.as_deref() == Some(name.as_str());
                proto_chips = proto_chips.child(
                    div()
                        .id(SharedString::from(format!("stats-proto-{name}")))
                        .px_2p5()
                        .py_1()
                        .rounded_full()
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
                            this.protocol_filter = Some(name.clone());
                            cx.notify();
                        }))
                        .child(format!(
                            "{} ({})",
                            p.protocol,
                            bytes_to_size(p.received_bytes)
                        )),
                );
            }

            content = content.child(proto_chips).child(
                h_flex()
                    .gap_3()
                    .child(kpi_card(
                        "Total Downloaded",
                        &bytes_to_size(total_dl),
                        palette.primary,
                        palette,
                    ))
                    .child(kpi_card(
                        "Peak Speed",
                        &format!("{}/s", bytes_to_size(peak_dl)),
                        palette.success,
                        palette,
                    ))
                    .child(kpi_card(
                        "Average Speed",
                        &format!("{}/s", bytes_to_size(avg_dl)),
                        palette.text_1,
                        palette,
                    ))
                    .child(kpi_card(
                        "Active Minutes",
                        &format!("{active_mins}m"),
                        palette.warning,
                        palette,
                    )),
            );

            let max_month = data
                .monthly
                .iter()
                .map(|m| m.total)
                .max()
                .unwrap_or(1)
                .max(1);
            let mut month_bars = h_flex()
                .h(px(140.))
                .items_end()
                .gap_2()
                .p_3()
                .rounded_lg()
                .bg(palette.surface_1)
                .border_1()
                .border_color(palette.border);
            for m in data.monthly.iter().rev().take(12).rev() {
                let val: u64 = if let Some(flt) = proto_flt {
                    m.protocols
                        .iter()
                        .filter(|p| p.protocol == flt)
                        .map(|p| p.received_bytes)
                        .sum()
                } else {
                    m.total
                };
                let frac = (val as f32 / max_month as f32).clamp(0.05, 1.0);
                month_bars = month_bars.child(
                    v_flex()
                        .flex_1()
                        .h_full()
                        .justify_end()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .w_full()
                                .h(gpui_kit::relative(frac))
                                .rounded_t_sm()
                                .bg(palette.primary),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.text_2)
                                .child(m.month.clone()),
                        ),
                );
            }

            let buckets = bucket_by_time(&raw_pts, 80, 180.0, |p| p.0);
            let sampled: Vec<(f64, f64)> = buckets
                .into_iter()
                .map(|b| {
                    let n = b.items.len().max(1) as f64;
                    let dl = b.items.iter().map(|i| i.1).sum::<f64>() / n;
                    let ul = b.items.iter().map(|i| i.2).sum::<f64>() / n;
                    (dl, ul)
                })
                .collect();
            let max_s = sampled.iter().map(|p| p.0.max(p.1)).fold(1.0_f64, f64::max);

            let mut speed_bars = h_flex()
                .h(px(120.))
                .items_end()
                .gap(px(2.))
                .p_3()
                .rounded_lg()
                .bg(palette.surface_1)
                .border_1()
                .border_color(palette.border);
            for pt in &sampled {
                let h_frac = (pt.0 / max_s).clamp(0.03, 1.0) as f32;
                speed_bars = speed_bars.child(
                    div()
                        .flex_1()
                        .h(gpui_kit::relative(h_frac))
                        .rounded_t_sm()
                        .bg(rgb(0x4c6ef5)),
                );
            }

            content = content
                .child(
                    v_flex()
                        .gap_1p5()
                        .child(
                            div()
                                .text_sm()
                                .font_medium()
                                .text_color(palette.text_1)
                                .child("Monthly Traffic"),
                        )
                        .child(month_bars),
                )
                .child(
                    v_flex()
                        .gap_1p5()
                        .child(
                            div()
                                .text_sm()
                                .font_medium()
                                .text_color(palette.text_1)
                                .child("Speed Timeline"),
                        )
                        .child(speed_bars),
                );
        }

        v_flex()
            .id("stats-view")
            .flex_1()
            .h_full()
            .overflow_y_scroll()
            .p_5()
            .gap_4()
            .bg(palette.bg)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_lg()
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child(t.t("subnav.stats")),
                    )
                    .child(
                        h_flex().gap_2().items_center().child(range_bar).child(
                            Button::new("stats-refresh")
                                .small()
                                .loading(self.loading)
                                .icon(IconName::RefreshCw)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.reload(window, cx);
                                })),
                        ),
                    ),
            )
            .child(content)
            .test_support()
    }
}

fn kpi_card(
    label: &str,
    value: &str,
    accent: gpui_kit::Hsla,
    palette: RisukoPalette,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .p_3()
        .rounded_lg()
        .bg(palette.surface_1)
        .border_1()
        .border_color(palette.border)
        .gap_1()
        .child(
            div()
                .text_xs()
                .text_color(palette.text_2)
                .child(label.to_string()),
        )
        .child(
            div()
                .text_lg()
                .font_bold()
                .text_color(accent)
                .child(value.to_string()),
        )
}
