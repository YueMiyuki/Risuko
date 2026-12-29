use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::base::{LayoutDirection, LogicalStyledExt as _};
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    canvas, div, px, transparent_black, App, Bounds, Context, FocusHandle, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseMoveEvent, ParentElement as _, Pixels,
    Render, Role, StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _,
    Window,
};
use risuko_core::utils::format::{bytes_to_size, format_speed};

use super::data::{Form, Series, Stop, Trace, Way};
use super::look::{line_key, protocol_name, trace_color, trace_name};
use super::paint::Drawing;
use crate::ui::kit::TextStyle as _;
use crate::ui::shared::i18n;
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::theme::{sp, tabular_nums, Palette};

const RING_ROOM: f32 = 4.;
// How far the chart reaches past what it is put in, so that its labels line up with the text there
pub const BLEED: f32 = RING_ROOM + 2.;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Labels {
    Shown,
    Hidden,
}

// Where the last paint put the chart, for the pointer and the tooltip
#[derive(Clone, Copy, Default)]
struct Placed {
    whole: Bounds<Pixels>,
    plot: Bounds<Pixels>,
}

fn nearest(stops: &[Stop], at: f32) -> Option<usize> {
    let after = stops.partition_point(|stop| stop.at < at);
    let near = [after.checked_sub(1), Some(after)];
    let near = near.into_iter().flatten().filter(|&i| i < stops.len());
    near.min_by(|&a, &b| {
        (stops[a].at - at)
            .abs()
            .total_cmp(&(stops[b].at - at).abs())
    })
}

pub struct Chart {
    id: &'static str,
    name: &'static str,
    series: Rc<Series>,
    labels: Labels,
    cursor: Option<usize>,
    placed: Rc<Cell<Placed>>,
    focus: FocusHandle,
    _left: Subscription,
}

struct TipRow {
    color: Hsla,
    way: Way,
    name: String,
    value: String,
}

struct Tip {
    title: String,
    rows: Vec<TipRow>,
}

impl Tip {
    fn spoken(&self) -> String {
        let rows = self.rows.iter();
        let rows: Vec<_> = rows.map(|r| format!("{} {}", r.name, r.value)).collect();
        if rows.is_empty() {
            return self.title.clone();
        }
        format!("{}: {}", self.title, rows.join(", "))
    }

    fn view(self, p: &Palette, cx: &App) -> gpui_kit::Div {
        let rows = self.rows.into_iter().map(|row| {
            h_flex()
                .flex_row_dir(cx)
                .gap(gap::PEER)
                .child(line_key(row.color, row.way))
                .child(div().flex_1().text_color(p.text_2).child(row.name))
                .child(div().ps(gap::GROUP, cx).font_medium().child(row.value))
        });
        v_flex()
            .absolute()
            .top_0()
            .p(inset::CONTROL)
            .gap(gap::BOUND)
            .rounded(radius::CONTROL)
            .bg(p.popover)
            .border_1()
            .border_color(p.border)
            .shadow(p.shadow_2())
            .whitespace_nowrap()
            .text_size(sp(11.5))
            .text_color(p.text_1)
            .font_features(tabular_nums())
            .child(div().font_semibold().child(self.title))
            .children(rows)
    }
}

impl Chart {
    pub fn new(
        id: &'static str,
        name: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let left = cx.on_blur(&focus, window, |chart, _, cx| chart.point_at(None, cx));
        Self {
            id,
            name,
            series: Rc::default(),
            labels: Labels::Shown,
            cursor: None,
            placed: Rc::default(),
            focus,
            _left: left,
        }
    }

    pub fn series(&self) -> &Series {
        &self.series
    }

    // The pointer or the keyboard stays where it was when new numbers arrive
    pub fn show(&mut self, series: Series, labels: Labels, cx: &mut Context<Self>) {
        let was_at = self.cursor.and_then(|i| self.series.stops.get(i));
        self.cursor = was_at.and_then(|stop| nearest(&series.stops, stop.at));
        self.series = Rc::new(series);
        self.labels = labels;
        cx.notify();
    }

    fn point_at(&mut self, cursor: Option<usize>, cx: &mut Context<Self>) {
        if self.cursor != cursor {
            self.cursor = cursor;
            cx.notify();
        }
    }

    fn follow(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let plot = self.placed.get().plot;
        let mut at = (event.position.x - plot.left()) / plot.size.width.max(px(1.));
        if LayoutDirection::global(cx).is_rtl() {
            at = 1. - at;
        }
        self.point_at(nearest(&self.series.stops, at), cx);
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(last) = self.series.stops.len().checked_sub(1) else {
            return;
        };
        let (back, forth) = if LayoutDirection::global(cx).is_rtl() {
            ("right", "left")
        } else {
            ("left", "right")
        };
        let next = match event.keystroke.key.as_str() {
            key if key == back => Some(self.cursor.map_or(last, |i| i.saturating_sub(1))),
            key if key == forth => Some(self.cursor.map_or(0, |i| (i + 1).min(last))),
            "home" => Some(0),
            "end" => Some(last),
            "escape" if self.cursor.is_some() => None,
            _ => return,
        };
        cx.stop_propagation();
        self.point_at(next, cx);
    }

    fn row(&self, line: &Trace, value: u64, p: &Palette, cx: &App) -> TipRow {
        TipRow {
            color: trace_color(line, p),
            way: line.way,
            name: match (&self.series.form, &line.protocol) {
                (Form::Bars, Some(protocol)) => protocol_name(protocol, cx),
                (Form::Bars | Form::Lines, _) => trace_name(line, cx),
            },
            value: match self.series.form {
                Form::Lines => format_speed(value),
                Form::Bars => bytes_to_size(value),
            },
        }
    }

    fn tip(&self, p: &Palette, cx: &App) -> Option<Tip> {
        let index = self.cursor?;
        let stop = self.series.stops.get(index)?;
        let at = |line: &Trace| line.values.get(index).copied().unwrap_or(0);
        let mut lines: Vec<&Trace> = self.series.traces.iter().collect();
        let mut title = stop.title.clone();
        // Among many, the idle ones are left out
        if self.series.form == Form::Bars || lines.len() > 2 {
            lines.retain(|line| at(line) > 0);
        }
        if self.series.form == Form::Bars {
            let total = lines.iter().map(|line| at(line)).sum();
            title = i18n(cx).line([title, bytes_to_size(total)]);
        } else if lines.is_empty() {
            title = i18n(cx).line([title, format_speed(0)]);
        }
        lines.sort_by_key(|line| std::cmp::Reverse(at(line)));
        let rows = lines.iter().map(|line| self.row(line, at(line), p, cx));
        Some(Tip {
            title,
            rows: rows.collect(),
        })
    }

    // What a screen reader hears: the value under the cursor, else the peaks
    fn summary(&self, tip: Option<&Tip>, p: &Palette, cx: &App) -> String {
        let name = crate::ui::shared::tr(self.name, cx);
        match tip {
            Some(tip) => format!("{name}. {}", tip.spoken()),
            None => {
                let traces = self.series.traces.iter();
                let peaks = Tip {
                    title: name,
                    rows: traces.map(|t| self.row(t, t.peak, p, cx)).collect(),
                };
                peaks.spoken()
            }
        }
    }
}

impl Render for Chart {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let tip = self.tip(&p, cx);
        let summary = self.summary(tip.as_ref(), &p, cx);
        let (series, labels, cursor) = (self.series.clone(), self.labels, self.cursor);
        let placed = self.placed.clone();
        let tip = tip.and_then(|tip| {
            let stop = self.series.stops.get(self.cursor?)?;
            let Placed { whole, plot } = self.placed.get();
            let is_mirrored = LayoutDirection::global(cx).is_rtl();
            let at = if is_mirrored { 1. - stop.at } else { stop.at };
            let x = px(RING_ROOM) + plot.left() - whole.left() + plot.size.width * at;
            // It opens to the side that has more room
            let width = whole.size.width + px(2. * RING_ROOM);
            Some(tip.view(&p, cx).map(|el| {
                if x > width / 2. {
                    el.right(width - x + gap::GROUP)
                } else {
                    el.left(x + gap::GROUP)
                }
            }))
        });
        div()
            .id(self.id)
            .role(Role::Figure)
            .aria_label(summary)
            .relative()
            .size_full()
            .rounded(radius::INNER)
            // Room between the focus ring and the labels
            .px(px(RING_ROOM))
            // A shadow ring would show through the whole chart
            .border_2()
            .border_color(transparent_black())
            .track_focus(&self.focus)
            .focus_visible(move |s| s.border_color(p.primary.opacity(0.5)))
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_move(cx.listener(Self::follow))
            .on_hover(cx.listener(|this, is_over: &bool, window, cx| {
                // A key press also ends the hover, and it must keep the cursor it just set
                if !*is_over && !window.last_input_was_keyboard() {
                    this.point_at(None, cx);
                }
            }))
            .child(
                canvas(
                    move |whole, window, cx| {
                        let drawing = Drawing::prepare(series, labels, cursor, whole, window, cx);
                        placed.set(Placed {
                            whole,
                            plot: drawing.plot,
                        });
                        drawing
                    },
                    |_, drawing, window, cx| drawing.paint(window, cx),
                )
                .size_full(),
            )
            .children(tip)
            .note(&p)
            .test_support()
    }
}
