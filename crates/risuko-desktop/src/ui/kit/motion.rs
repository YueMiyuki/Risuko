use std::time::Duration;

use gpui_kit::base::animation::cubic_bezier;
use gpui_kit::base::motion::{transition, Presence, Transition, TransitionId};
use gpui_kit::{
    px, Animation, AnimationExt as _, AnyElement, App, ElementId, IntoElement, Pixels, Styled,
    Window,
};

pub const FADE: Duration = Duration::from_millis(140);

fn ease_out() -> impl Fn(f32) -> f32 + 'static {
    cubic_bezier(0.25, 1., 0.5, 1.)
}

pub fn quick(ms: u64) -> Transition {
    Transition::new(Duration::from_millis(ms)).ease(ease_out())
}

pub fn glide(
    id: impl Into<TransitionId>,
    target: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Pixels {
    transition(id, target, quick(180), window, cx)
}

// How far something is there, or None once it is gone
pub fn presence(
    id: impl Into<TransitionId>,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> Option<f32> {
    let sample = Presence::new(id, open)
        .transition(quick(if open { 160 } else { 120 }))
        .sample(window, cx);
    sample
        .should_render()
        .then(|| sample.progress.clamp(0., 1.))
}

pub fn fade_in<E: IntoElement + Styled + 'static>(
    id: impl Into<ElementId>,
    leaving: bool,
    rise: f32,
    el: E,
    cx: &App,
) -> AnyElement {
    if cx.reduce_motion() {
        return el.into_any_element();
    }
    let id = ElementId::from((id.into(), if leaving { "out" } else { "in" }));
    let animation = Animation::new(FADE).with_easing(ease_out());
    el.with_animation(id, animation, move |el, t| {
        if leaving {
            el.opacity(1. - t)
        } else {
            el.opacity(t).relative().top(px(rise * (1. - t)))
        }
    })
    .into_any_element()
}
