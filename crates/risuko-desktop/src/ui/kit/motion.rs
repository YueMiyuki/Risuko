use std::time::{Duration, Instant};

use gpui_kit::base::animation::cubic_bezier;
use gpui_kit::base::motion::{Presence, Transition, TransitionId, TransitionState};
use gpui_kit::base::LayoutDirection;
use gpui_kit::{
    div, px, Animation, AnimationExt as _, AnyElement, App, Axis, Div, ElementId, IntoElement,
    Styled, Window,
};

pub const FADE: Duration = Duration::from_millis(140);
const PAGE: Duration = Duration::from_millis(260);
const PAGE_STEP: f32 = 16.;

fn ease_out() -> impl Fn(f32) -> f32 + 'static {
    cubic_bezier(0.25, 1., 0.5, 1.)
}

pub fn quick(ms: u64) -> Transition {
    Transition::new(Duration::from_millis(ms)).ease(ease_out())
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

struct Turned {
    at: usize,
    since: Instant,
    from: f32,
    motion: TransitionState<f32>,
}

// Holds one page out of a list of them. The next one comes in from its side of that list
pub fn page_slot(
    id: impl Into<ElementId>,
    at: usize,
    axis: Axis,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let now = cx.background_executor().now();
    let turned = window.use_keyed_state(id, cx, |_, _| Turned {
        at,
        since: now,
        from: 0.,
        motion: TransitionState::default(),
    });
    let (away, t) = turned.update(cx, |turned, cx| {
        let timing = Transition::new(PAGE).ease(ease_out());
        // A slot that is new itself still comes in with the page around it
        let is_new = now.duration_since(turned.since) < PAGE;
        if turned.at != at && !is_new {
            let is_later = at > turned.at;
            turned.from = if is_later { PAGE_STEP } else { -PAGE_STEP };
            turned.motion = TransitionState::default();
            turned.motion.sample(0., timing.clone(), window, cx);
        }
        turned.at = at;
        let t = turned.motion.sample(1., timing, window, cx).value;
        (px(turned.from * (1. - t)), t)
    });
    // Never empty, not even in the first frame
    let slot = div().opacity(0.3 + 0.7 * t);
    match axis {
        Axis::Vertical => slot.top(away),
        Axis::Horizontal if LayoutDirection::global(cx).is_rtl() => slot.left(-away),
        Axis::Horizontal => slot.left(away),
    }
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
