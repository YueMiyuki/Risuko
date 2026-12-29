use std::rc::Rc;

use gpui_kit::base::LayoutDirection;
use gpui_kit::{
    fill, point, px, size, App, Bounds, Corners, Hsla, Pixels, Point, ShapedLine, SharedString,
    TextAlign, TextRun, Window,
};

use super::chart::Labels;
use super::data::{Form, Series, Way};
use super::look::trace_color;
use crate::ui::kit::{trace, Stroke, Under};
use crate::ui::spacing::{gap, radius};
use crate::ui::theme::{sp, Palette};

const TOP_ROOM: f32 = 7.;
const AXIS_TEXT: f32 = 10.5;
const BAR_MAX: f32 = 24.;
// Keeps the first and the last line off the ends of the grid
const LINE_INSET: f32 = 8.;

struct Tick {
    value: u64,
    label: String,
}

// Round steps in the unit that suits the largest value
fn axis_ticks(max: u64, steps: u64) -> Vec<Tick> {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    const NICE: [f64; 8] = [1., 2., 3., 4., 5., 6., 8., 10.];
    let mut unit = 0;
    let mut scale = 1u64;
    let mut raw = max as f64 / steps.max(1) as f64;
    while raw >= 512. && unit + 1 < UNITS.len() {
        raw /= 1024.;
        scale *= 1024;
        unit += 1;
    }
    let raw = raw.max(1.);
    let magnitude = 10f64.powf(raw.log10().floor());
    let mut steps_up = NICE.iter().map(|n| n * magnitude);
    let step = steps_up.find(|step| *step >= raw).unwrap_or(raw).round() as u64;
    (0..=steps)
        .map(|i| Tick {
            value: (step * i).saturating_mul(scale),
            label: format!("{} {}", step * i, UNITS[unit]),
        })
        .collect()
}

fn shape(text: String, color: Hsla, window: &mut Window) -> ShapedLine {
    let run = TextRun {
        len: text.len(),
        font: window.text_style().font(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let size = sp(AXIS_TEXT).to_pixels(window.rem_size());
    let system = window.text_system();
    system.shape_line(SharedString::from(text), size, &[run], None)
}

pub struct Drawing {
    series: Rc<Series>,
    cursor: Option<usize>,
    is_mirrored: bool,
    p: Palette,
    // Value labels with their height, then the labels below
    ticks: Vec<(u64, Option<ShapedLine>)>,
    marks: Vec<(f32, ShapedLine)>,
    grid: Bounds<Pixels>,
    // The part of the grid that the values fill
    pub plot: Bounds<Pixels>,
    line: Pixels,
}

impl Drawing {
    pub fn prepare(
        series: Rc<Series>,
        labels: Labels,
        cursor: Option<usize>,
        whole: Bounds<Pixels>,
        window: &mut Window,
        cx: &App,
    ) -> Self {
        let p = Palette::current(cx);
        let is_mirrored = LayoutDirection::global(cx).is_rtl();
        let line = sp(AXIS_TEXT + 3.5).to_pixels(window.rem_size());
        let steps = match series.form {
            Form::Lines => 3,
            Form::Bars => 2,
        };
        let suffix = match series.form {
            Form::Lines => "/s",
            Form::Bars => "",
        };
        let ticks: Vec<_> = axis_ticks(series.max, steps)
            .into_iter()
            .map(|tick| {
                let label = (labels == Labels::Shown)
                    .then(|| shape(format!("{}{suffix}", tick.label), p.text_3, window));
                (tick.value, label)
            })
            .collect();
        let marks: Vec<_> = match labels {
            Labels::Shown => series
                .marks
                .iter()
                .map(|(at, text)| (*at, shape(text.clone(), p.text_3, window)))
                .collect(),
            Labels::Hidden => Vec::new(),
        };
        let widest = ticks.iter().filter_map(|(_, label)| label.as_ref());
        let widest = widest.map(|label| label.width).fold(px(0.), Pixels::max);
        let side = if widest > px(0.) {
            widest + gap::PEER
        } else {
            px(0.)
        };
        let below = if marks.is_empty() {
            px(1.)
        } else {
            line + gap::BOUND
        };
        let left = if is_mirrored {
            whole.left()
        } else {
            whole.left() + side
        };
        let top = whole.top() + px(TOP_ROOM);
        let grid = Bounds::new(
            point(left, top),
            size(
                (whole.size.width - side).max(px(1.)),
                (whole.size.height - px(TOP_ROOM) - below).max(px(1.)),
            ),
        );
        let inset = match series.form {
            Form::Lines => px(LINE_INSET),
            Form::Bars => px(0.),
        };
        let plot = Bounds::new(
            point(grid.left() + inset, grid.top()),
            size((grid.size.width - inset * 2.).max(px(1.)), grid.size.height),
        );
        Self {
            series,
            cursor,
            is_mirrored,
            p,
            ticks,
            marks,
            grid,
            plot,
            line,
        }
    }

    fn x(&self, at: f32) -> Pixels {
        let at = if self.is_mirrored { 1. - at } else { at };
        self.plot.left() + self.plot.size.width * at
    }

    fn y(&self, value: u64) -> Pixels {
        let top = self.ticks.last().map_or(1, |(value, _)| *value).max(1);
        let share = (value as f32 / top as f32).min(1.);
        self.plot.bottom() - self.plot.size.height * share
    }

    fn text(&self, label: &ShapedLine, at: Point<Pixels>, window: &mut Window, cx: &mut App) {
        let _ = label.paint(at, self.line, TextAlign::Left, None, window, cx);
    }

    fn axes(&self, window: &mut Window, cx: &mut App) {
        for (value, label) in &self.ticks {
            let y = self.y(*value);
            let color = if *value == 0 {
                self.p.border_strong
            } else {
                self.p.border
            };
            let rule = Bounds::new(
                point(self.grid.left(), y),
                size(self.grid.size.width, px(1.)),
            );
            window.paint_quad(fill(rule, color));
            if let Some(label) = label {
                let x = if self.is_mirrored {
                    self.grid.right() + gap::PEER
                } else {
                    self.grid.left() - gap::PEER - label.width
                };
                self.text(label, point(x, y - self.line / 2.), window, cx);
            }
        }
        // Every nth mark from the newest back. The outer ones move inwards by half their width
        let widest = self.marks.iter().map(|(_, label)| label.width);
        let room = widest.fold(px(0.), Pixels::max) * 1.5 + gap::GROUP;
        let fitting = (self.grid.size.width / room).floor().max(1.) as usize;
        let every = self.marks.len().div_ceil(fitting).max(1);
        for (at, label) in self.marks.iter().rev().step_by(every) {
            let most = (self.grid.right() - label.width).max(self.grid.left());
            let x = (self.x(*at) - label.width / 2.).clamp(self.grid.left(), most);
            let at = point(x, self.grid.bottom() + gap::BOUND);
            self.text(label, at, window, cx);
        }
    }

    fn dot(&self, at: Point<Pixels>, radius: f32, color: Hsla, window: &mut Window) {
        let around = Bounds::new(
            at - point(px(radius), px(radius)),
            size(px(radius * 2.), px(radius * 2.)),
        );
        window.paint_quad(fill(around, color).corner_radii(px(radius)));
    }

    fn lines(&self, window: &mut Window) {
        let tinted = self.series.traces.len() <= 2;
        for line in &self.series.traces {
            let color = trace_color(line, &self.p);
            let points: Vec<_> = self
                .series
                .stops
                .iter()
                .zip(&line.values)
                .map(|(stop, value)| point(self.x(stop.at), self.y(*value)))
                .collect();
            if let [only] = points[..] {
                self.dot(only, 2.5, color, window);
                continue;
            }
            let (stroke, under) = match line.way {
                Way::Down if tinted => (Stroke::Solid, Under::Tinted),
                Way::Down => (Stroke::Solid, Under::Empty),
                Way::Up => (Stroke::Dashed, Under::Empty),
            };
            trace(&points, self.plot.bottom(), color, stroke, under, window);
        }
        let Some(index) = self.cursor else {
            return;
        };
        let Some(stop) = self.series.stops.get(index) else {
            return;
        };
        let x = self.x(stop.at);
        let rule = Bounds::new(
            point(x, self.plot.top()),
            size(px(1.), self.plot.size.height),
        );
        window.paint_quad(fill(rule, self.p.text_3.opacity(0.6)));
        for line in &self.series.traces {
            let at = point(x, self.y(line.values.get(index).copied().unwrap_or(0)));
            self.dot(at, 5., self.p.surface_1, window);
            self.dot(at, 3., trace_color(line, &self.p), window);
        }
    }

    fn bars(&self, window: &mut Window) {
        let slot = self.plot.size.width / self.series.stops.len().max(1) as f32;
        let width = (slot * 0.64).min(px(BAR_MAX)).max(px(1.));
        for (index, stop) in self.series.stops.iter().enumerate() {
            let x = self.x(stop.at) - width / 2.;
            if self.cursor == Some(index) {
                let behind = Bounds::new(
                    point(self.x(stop.at) - slot / 2., self.plot.top()),
                    size(slot, self.plot.size.height),
                );
                window.paint_quad(fill(behind, self.p.fill).corner_radii(px(4.)));
            }
            let parts: Vec<_> = self
                .series
                .traces
                .iter()
                .filter_map(|t| Some((t, t.values.get(index).copied().filter(|v| *v > 0)?)))
                .collect();
            let mut below = 0u64;
            for (part, (bar, value)) in parts.iter().enumerate() {
                let base = self.y(below);
                below = below.saturating_add(*value);
                let top = self.y(below).min(base - px(1.));
                let is_last = part + 1 == parts.len();
                let radius = if is_last {
                    (width / 2.).min(radius::MARK).min(base - top)
                } else {
                    px(0.)
                };
                let part = Bounds::new(point(x, top), size(width, base - top));
                let round = Corners {
                    top_left: radius,
                    top_right: radius,
                    bottom_left: px(0.),
                    bottom_right: px(0.),
                };
                window.paint_quad(fill(part, trace_color(bar, &self.p)).corner_radii(round));
            }
        }
    }

    pub fn paint(&self, window: &mut Window, cx: &mut App) {
        self.axes(window, cx);
        match self.series.form {
            Form::Lines => self.lines(window),
            Form::Bars => self.bars(window),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axis_ticks_are_round_and_cover_the_peak() {
        let labels = |max: u64, steps: u64| -> Vec<String> {
            let ticks = axis_ticks(max, steps).into_iter();
            ticks.map(|t| t.label).collect()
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
