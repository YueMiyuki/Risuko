use gpui_kit::{
    canvas, point, px, App, Bounds, Hsla, IntoElement, ParentElement as _, PathBuilder, Pixels,
    Styled as _, Window,
};

use crate::ui::theme::Palette;

const STROKE: Pixels = px(1.5);

pub struct Line {
    pub values: Vec<u64>,
    pub color: Hsla,
}

fn points(
    line: &Line,
    slots: usize,
    max: u64,
    area: Bounds<Pixels>,
) -> Vec<gpui_kit::Point<Pixels>> {
    let from = line.values.len().saturating_sub(slots);
    let shown = &line.values[from..];
    let step = area.size.width / slots.saturating_sub(1).max(1) as f32;
    let first = slots.saturating_sub(shown.len());
    let room = area.size.height - STROKE;
    let place = |(index, value): (usize, &u64)| {
        let share = *value as f32 / max.max(1) as f32;
        point(
            area.left() + step * (first + index) as f32,
            area.bottom() - STROKE / 2. - room * share.min(1.),
        )
    };
    shown.iter().enumerate().map(place).collect()
}

fn paint(line: &Line, slots: usize, max: u64, area: Bounds<Pixels>, window: &mut Window) {
    let points = points(line, slots, max, area);
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return;
    };
    let mut below = PathBuilder::fill();
    below.move_to(point(first.x, area.bottom()));
    let mut stroke = PathBuilder::stroke(STROKE);
    stroke.move_to(*first);
    for at in &points {
        below.line_to(*at);
        stroke.line_to(*at);
    }
    below.line_to(point(last.x, area.bottom()));
    below.close();
    if let Ok(path) = below.build() {
        window.paint_path(path, line.color.opacity(0.12));
    }
    if let Ok(path) = stroke.build() {
        window.paint_path(path, line.color);
    }
}

// The newest value is at the right end, the last line lies on top
pub fn line_chart(
    lines: Vec<Line>,
    slots: usize,
    max: u64,
    height: f32,
    cx: &App,
) -> impl IntoElement {
    let p = Palette::current(cx);
    gpui_kit::div()
        .w_full()
        .h(px(height))
        .border_b_1()
        .border_color(p.border)
        .child(
            canvas(
                |_, _, _| {},
                move |area, (), window, _| {
                    for line in &lines {
                        paint(line, slots, max, area, window);
                    }
                },
            )
            .size_full(),
        )
}
