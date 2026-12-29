use std::time::{Duration, Instant};

use gpui_kit::base::animation::cubic_bezier;
use gpui_kit::base::motion::{MotionStatus, Presence, Transition, TransitionId, TransitionState};
use gpui_kit::base::LayoutDirection;
use gpui_kit::{
    div, px, Animation, AnimationExt as _, AnyElement, App, Axis, Div, ElementId, IntoElement,
    Styled, Window,
};

pub const FADE: Duration = Duration::from_millis(140);
pub const PAGE_OUT: Duration = Duration::from_millis(100);
const PAGE_IN: Duration = Duration::from_millis(220);
const PAGE_STEP: f32 = 64.;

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

struct Slot<T> {
    page: T,
    since: Instant,
    // From -1 to 1, the page is fully there at 0
    away: TransitionState<f32>,
}

// Holds one page out of a list of them and tells which one to draw: the old one until it has
// faded out, then the next one, which comes in from its side of that list
pub fn page_slot<T: Copy + PartialOrd + 'static>(
    id: impl Into<ElementId>,
    next: T,
    axis: Axis,
    window: &mut Window,
    cx: &mut App,
) -> (T, Div) {
    let now = cx.background_executor().now();
    let slot = window.use_keyed_state(id, cx, |_, _| Slot {
        page: next,
        since: now,
        away: TransitionState::default(),
    });
    let (page, away) = slot.update(cx, |slot, cx| {
        // A slot that is new itself still comes in with the page around it
        if now.duration_since(slot.since) < PAGE_IN {
            slot.page = next;
        }
        let enter = Transition::new(PAGE_IN).ease(cubic_bezier(0., 0., 0.2, 1.));
        if slot.page != next {
            let leave = Transition::new(PAGE_OUT).ease(|t| t);
            let side = if next > slot.page { 1. } else { -1. };
            let away = slot.away.sample(-side, leave, window, cx);
            if away.status == MotionStatus::Running {
                return (slot.page, away.value);
            }
            slot.page = next;
            slot.away = TransitionState::default();
            slot.away.sample(side, enter.clone(), window, cx);
        }
        (slot.page, slot.away.sample(0., enter, window, cx).value)
    });
    let (slot, by) = (div().opacity(1. - away * away), px(away * PAGE_STEP));
    let slot = match axis {
        Axis::Vertical => slot.top(by),
        Axis::Horizontal if LayoutDirection::global(cx).is_rtl() => slot.left(-by),
        Axis::Horizontal => slot.left(by),
    };
    (page, slot)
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

#[cfg(test)]
mod tests {
    use gpui_kit::{
        AbsoluteLength, AppContext as _, Context, DefiniteLength, Length, Pixels, Render,
        TestAppContext, WindowOptions,
    };

    use super::*;

    struct Pages {
        next: u8,
        drawn: (u8, Option<f32>, Option<Pixels>),
    }

    impl Render for Pages {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let (page, mut slot) = page_slot("slot", self.next, Axis::Vertical, window, cx);
            let style = slot.style();
            let top = match style.inset.top {
                Some(Length::Definite(DefiniteLength::Absolute(AbsoluteLength::Pixels(top)))) => {
                    Some(top)
                }
                _ => None,
            };
            self.drawn = (page, style.opacity, top);
            slot
        }
    }

    #[gpui_kit::test]
    fn the_old_page_leaves_before_the_next_one_comes_from_its_side(cx: &mut TestAppContext) {
        let (_, pages) = cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(false);
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|_| Pages {
                    next: 1,
                    drawn: (0, None, None),
                })
            })
            .expect("open window")
        });
        for (next, wait, page, opacity, top) in [
            (1, 300, 1, 1., 0.),
            (2, 0, 1, 1., 0.),
            (2, 50, 1, 0.75, -32.),
            (1, 0, 1, 0.75, -32.),
            (1, 220, 1, 1., 0.),
            (2, 0, 1, 1., 0.),
            (2, 100, 2, 0., 64.),
            (2, 220, 2, 1., 0.),
            (1, 0, 2, 1., 0.),
            (1, 100, 1, 0., -64.),
            (1, 220, 1, 1., 0.),
        ] {
            cx.executor().advance_clock(Duration::from_millis(wait));
            pages.update(cx, |pages, cx| {
                pages.next = next;
                cx.notify();
            });
            cx.run_until_parked();
            let drawn = cx.read(|cx| pages.read(cx).drawn);
            assert_eq!(drawn, (page, Some(opacity), Some(px(top))), "{next} {wait}");
        }
    }
}
