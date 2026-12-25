use std::time::{Duration, Instant};

use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, relative, Animation, AnimationExt as _, App, ElementId, Hsla, IntoElement,
    ParentElement as _, RenderOnce, Styled as _, Window,
};

use crate::ui::theme::Palette;

const MOVE: Duration = Duration::from_millis(200);
// 30 frames a second, more would draw the whole window on every display frame
const STEPS: usize = 6;
const VISIBLE_JUMP: f32 = 3.;

pub fn meter(fraction: f32, color: Hsla, height: f32, cx: &App) -> gpui_kit::Div {
    let p = Palette::current(cx);
    div()
        .flex()
        .flex_row_dir(cx)
        .w_full()
        .h(px(height))
        .rounded_full()
        .overflow_hidden()
        .bg(p.fill)
        .child(
            div()
                .h_full()
                .w(relative(fraction.clamp(0., 1.)))
                .rounded_full()
                .bg(color),
        )
}

#[derive(Clone, Copy)]
struct Move {
    from: f32,
    to: f32,
    started: Instant,
}

#[derive(IntoElement)]
pub struct Meter {
    id: ElementId,
    fraction: f32,
    color: Hsla,
    height: f32,
}

impl Meter {
    pub fn new(id: impl Into<ElementId>, fraction: f32, color: Hsla, height: f32) -> Self {
        Self {
            id: id.into(),
            fraction: fraction.clamp(0., 1.),
            color,
            height,
        }
    }
}

impl RenderOnce for Meter {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            fraction: to,
            color,
            height,
        } = self;
        let now = cx.background_executor().now();
        let state = window.use_keyed_state(id.clone(), cx, |_, _| Move {
            from: to,
            to,
            started: now,
        });
        let last = *state.read(cx);
        if (last.to - to).abs() > f32::EPSILON {
            let jump = (to - last.to).abs() * f32::from(window.viewport_size().width);
            state.update(cx, |state, _| {
                *state = Move {
                    from: if jump < VISIBLE_JUMP { to } else { last.to },
                    to,
                    started: now,
                };
            });
        }
        let Move { from, started, .. } = *state.read(cx);
        let still = cx.reduce_motion() || (from - to).abs() <= f32::EPSILON;
        if still || now.duration_since(started) >= MOVE {
            return meter(to, color, height, cx).into_any_element();
        }
        let p = Palette::current(cx);
        let turn = ElementId::from((id, format!("{to}")));
        div()
            .flex()
            .flex_row_dir(cx)
            .w_full()
            .h(px(height))
            .rounded_full()
            .overflow_hidden()
            .bg(p.fill)
            .map(|track| {
                track.child(
                    div().h_full().rounded_full().bg(color).with_animation(
                        turn,
                        Animation::new(MOVE).with_steps(STEPS),
                        move |fill, t| fill.w(relative(from + (to - from) * t)),
                    ),
                )
            })
            .into_any_element()
    }
}
