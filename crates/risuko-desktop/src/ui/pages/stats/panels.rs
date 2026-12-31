use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, Context, Div, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};
use risuko_core::stats_timeline::StatsPreset;
use risuko_core::utils::format::{bytes_to_size, format_speed};

use super::chart::{Chart, Labels, BLEED};
use super::data::{Direction, Range, Split, Stats, Way};
use super::look::{line_key, protocol_color, protocol_name, trace_color, trace_name};
use super::StatsPage;
use crate::ui::kit::{check, icon, meter, DateTimeField, Tabs, TextStyle as _};
use crate::ui::shared::{prefs, tr};
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::theme::{sp, tabular_nums, Palette};

const PAIR_WIDTH: f32 = 340.;
const SPEED_MIN_HEIGHT: f32 = 150.;
const BOTTOM_HEIGHT: f32 = 196.;

fn card(p: &Palette, cx: &App) -> Div {
    let bordered = prefs(cx).ui_layout().chrome_borders;
    v_flex()
        .rounded(radius::CARD)
        .bg(p.surface_1)
        .when(bordered, |el| el.border_1().border_color(p.border))
        .p(inset::WELL)
}

fn heading(text: String, p: &Palette) -> Div {
    div().heading(p).child(text)
}

// The one line a box shows when it has nothing to draw
fn nothing(text: String, p: &Palette) -> Div {
    h_flex()
        .flex_1()
        .justify_center()
        .note(p)
        .child(crate::ui::paragraph::paragraph(text))
}

fn total(mark: IconName, label: String, value: String, note: String, p: &Palette, cx: &App) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .p(inset::WELL)
        .gap(gap::BOUND)
        .child(
            h_flex()
                .flex_row_dir(cx)
                .gap(gap::PEER)
                .child(icon(mark, 13., cx).text_color(p.text_3))
                .child(div().min_w_0().truncate().note(p).child(label)),
        )
        .child(
            div()
                .truncate()
                .text_size(sp(20.))
                .font_semibold()
                .font_features(tabular_nums())
                .text_color(p.text_1)
                .child(value),
        )
        // A missing note keeps the boxes the same height
        .child(div().h(sp(16.)).truncate().note(p).child(note))
}

pub fn totals(stats: &Stats, cx: &App) -> impl IntoElement {
    let p = Palette::current(cx);
    let peak = |mark, label: &str, way| {
        let (speed, at) = stats.peak(way);
        total(mark, tr(label, cx), format_speed(speed), at, &p, cx)
    };
    let received = total(
        IconName::Download,
        tr("stats.received", cx),
        bytes_to_size(stats.received),
        stats.covered(),
        &p,
        cx,
    );
    let (busiest, when) = match stats.busiest() {
        Some((label, bytes)) => (bytes_to_size(bytes), label.to_string()),
        None => ("—".to_string(), String::new()),
    };
    let busiest = total(
        IconName::ChartColumn,
        tr("stats.busiest", cx),
        busiest,
        when,
        &p,
        cx,
    );
    let first = [
        received,
        peak(IconName::ArrowDown, "stats.peak-down", Way::Down),
    ];
    let second = [peak(IconName::ArrowUp, "stats.peak-up", Way::Up), busiest];
    let pair = |boxes: [Div; 2]| {
        let pair = h_flex().flex_row_dir(cx).flex_1().min_w(px(PAIR_WIDTH));
        pair.children(boxes)
    };
    let bordered = prefs(cx).ui_layout().chrome_borders;
    h_flex()
        .id("stats-totals")
        .flex_row_dir(cx)
        .flex_wrap()
        .flex_shrink_0()
        .rounded(radius::CARD)
        .bg(p.surface_1)
        .when(bordered, |el| el.border_1().border_color(p.border))
        .child(pair(first))
        .child(pair(second))
        .test_support()
}

fn chart_box(chart: Entity<Chart>) -> Div {
    div()
        .absolute()
        .inset_0()
        .left(px(-BLEED))
        .right(px(-BLEED))
        .child(chart)
}

// The date buttons only show a date, so their group says which end it is
fn named(id: &'static str, name: String, field: Entity<DateTimeField>) -> impl IntoElement {
    div().id(id).role(Role::Group).aria_label(name).child(field)
}

impl StatsPage {
    pub(super) fn range_row(&self, is_wide: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let chosen = match self.range {
            Range::Last(preset) => Some(preset),
            Range::Between(..) => None,
        };
        let page = cx.weak_entity();
        let mut presets = Tabs::new(chosen, move |preset, window, cx| {
            let Some(preset) = preset else {
                return;
            };
            let _ = page.update(cx, |page, cx| page.choose(preset, window, cx));
        })
        .segments();
        for preset in StatsPreset::ALL {
            let tag = match preset {
                StatsPreset::Day => "1d",
                StatsPreset::Week => "7d",
                StatsPreset::Month => "30d",
                StatsPreset::SixMonths => "6mo",
                StatsPreset::Year => "1yr",
            };
            let id = SharedString::from(format!("stats-preset-{tag}"));
            let label = tr(&format!("stats.preset-{tag}"), cx);
            presets = presets.tab(id, label, Some(preset));
        }
        h_flex()
            .flex_row_dir(cx)
            .flex_shrink_0()
            .flex_wrap()
            .justify_between()
            .gap(gap::PEER)
            .child(presets)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .flex_wrap()
                    .gap(gap::PEER)
                    .child(named(
                        "stats-start",
                        tr("stats.start", cx),
                        self.from.clone(),
                    ))
                    // The arrow stays with the end when the row breaks
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .gap(gap::PEER)
                            .when(is_wide, |el| {
                                el.child(icon(IconName::ArrowRight, 13., cx).text_color(p.text_3))
                            })
                            .child(named("stats-end", tr("stats.end", cx), self.to.clone())),
                    ),
            )
    }

    fn speed_controls(&self, cx: &mut Context<Self>) -> Div {
        let page = cx.weak_entity();
        let split = Tabs::new(self.split, move |split, _, cx| {
            let _ = page.update(cx, |page, cx| {
                page.split = split;
                page.draw_speed(cx);
            });
        })
        .segments()
        .tab(
            "stats-split-overall",
            tr("stats.overall", cx),
            Split::Overall,
        )
        .tab(
            "stats-split-protocol",
            tr("stats.protocol", cx),
            Split::Protocol,
        );
        let page = cx.weak_entity();
        let direction = Tabs::new(self.direction, move |direction, _, cx| {
            let _ = page.update(cx, |page, cx| {
                page.direction = direction;
                page.draw_speed(cx);
            });
        })
        .segments()
        .tab("stats-dir-down", tr("stats.down", cx), Direction::Down)
        .tab("stats-dir-up", tr("stats.up", cx), Direction::Up)
        .tab("stats-dir-both", tr("stats.both", cx), Direction::Both);
        let page = cx.weak_entity();
        let has_labels = self.labels == Labels::Shown;
        let labels = tr("stats.labels", cx);
        let labels = check("stats-labels", has_labels, labels, move |on, _, cx| {
            let _ = page.update(cx, |page, cx| {
                page.labels = if on { Labels::Shown } else { Labels::Hidden };
                page.draw_speed(cx);
            });
        });
        h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .gap(gap::PEER)
            .child(labels)
            .child(split)
            .child(direction)
    }

    pub(super) fn speed_card(&self, stats: &Stats, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let head = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .justify_between()
            .gap(gap::PEER)
            .child(heading(tr("stats.speed", cx), &p))
            .child(self.speed_controls(cx));
        let lines = &self.speed.read(cx).series().traces;
        let legend = lines.iter().map(|line| {
            h_flex()
                .flex_row_dir(cx)
                .gap(gap::PEER)
                .note(&p)
                .child(line_key(trace_color(line, &p), line.way))
                .child(trace_name(line, cx))
                .child(div().text_color(p.text_1).child(format_speed(line.peak)))
        });
        let legend: Vec<Div> = legend.collect();
        let missing = if legend.is_empty() {
            Some("stats.speed-empty")
        } else {
            stats.has_few_speeds().then_some("stats.speed-few")
        };
        card(&p, cx)
            .id("stats-speed-card")
            .flex_1()
            .gap(gap::PEER)
            .child(head)
            .map(|el| {
                if let Some(missing) = missing {
                    el.min_h(px(SPEED_MIN_HEIGHT))
                        .child(nothing(tr(missing, cx), &p))
                } else {
                    el.child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h(px(SPEED_MIN_HEIGHT))
                            .child(chart_box(self.speed.clone())),
                    )
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .flex_wrap()
                            .gap_x(gap::SECTION)
                            .gap_y(gap::BOUND)
                            .children(legend),
                    )
                }
            })
            .test_support()
    }

    pub(super) fn bottom_row(&self, stats: &Stats, is_wide: bool, cx: &App) -> Div {
        let p = Palette::current(cx);
        let has_received = stats.received > 0;
        let volume = card(&p, cx)
            .gap(gap::PEER)
            .child(heading(tr("stats.volume-chart-label", cx), &p))
            .map(|el| {
                if has_received {
                    el.child(
                        div()
                            .relative()
                            .flex_1()
                            .child(chart_box(self.volume.clone())),
                    )
                } else {
                    el.child(nothing(tr("stats.empty", cx), &p))
                }
            });
        let protocols = card(&p, cx)
            .gap(gap::PEER)
            .child(heading(tr("stats.protocol", cx), &p))
            .map(|el| {
                if has_received {
                    el.child(protocols(stats, &p, cx))
                } else {
                    el.child(nothing(tr("stats.empty", cx), &p))
                }
            });
        if is_wide {
            let share = |el: Div, part: f32| {
                let el = el.flex_grow(part).flex_basis(px(0.));
                el.min_w_0().h(px(BOTTOM_HEIGHT))
            };
            h_flex()
                .flex_row_dir(cx)
                .flex_shrink_0()
                .gap(gap::SECTION)
                .child(share(volume, 3.))
                .child(share(protocols, 2.))
        } else {
            v_flex()
                .flex_shrink_0()
                .gap(gap::SECTION)
                .child(volume.h(px(BOTTOM_HEIGHT)))
                .child(protocols)
        }
    }
}

fn protocols(stats: &Stats, p: &Palette, cx: &App) -> impl IntoElement {
    let rows = stats.totals.iter().map(|total| {
        let share = total.received_bytes as f32 / stats.received.max(1) as f32;
        let color = protocol_color(&total.protocol, p);
        h_flex()
            .flex_row_dir(cx)
            .flex_shrink_0()
            .gap(gap::PEER)
            .h(sp(22.))
            .body(p)
            .child(
                div()
                    .w(sp(80.))
                    .truncate()
                    .child(protocol_name(&total.protocol, cx)),
            )
            .child(div().flex_1().child(meter(share, color, 6., cx)))
            .child(
                div()
                    .w(sp(34.))
                    .text_end(cx)
                    .note(p)
                    .child(format!("{}%", (share * 100.).round())),
            )
            .child(
                div()
                    .w(sp(64.))
                    .text_end(cx)
                    .font_features(tabular_nums())
                    .text_color(p.text_2)
                    .child(bytes_to_size(total.received_bytes)),
            )
    });
    v_flex()
        .id("stats-protocols")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .children(rows)
}
