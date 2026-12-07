use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::animation::{cubic_bezier, EffectTransition};
use gpui_kit::base::motion::{transition, Presence, PresenceSample, Transition, TransitionId};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, radians, relative, Animation, AnimationExt as _, App, Div, ElementId, Hsla,
    IntoElement, Pixels, Styled, Window,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnterPreset {
    TabEnter,
    HeaderEnter,
    Fade,
    PromptIn,
}

pub fn risuko_ease_out() -> impl Fn(f32) -> f32 + 'static {
    cubic_bezier(0.25, 1.0, 0.5, 1.0)
}

pub fn ease_transition(ms: u64) -> Transition {
    Transition::new(Duration::from_millis(ms)).ease(risuko_ease_out())
}

pub fn mo_enter<E: IntoElement + Styled + 'static>(
    el: E,
    id: impl Into<ElementId>,
    preset: EnterPreset,
    cx: &App,
) -> gpui_kit::AnyElement {
    if cx.reduce_motion() {
        return el.into_any_element();
    }
    let (ms, y) = match preset {
        EnterPreset::TabEnter => (200, 5.),
        EnterPreset::HeaderEnter => (180, -5.),
        EnterPreset::Fade => (150, 0.),
        EnterPreset::PromptIn => (160, -6.),
    };
    EffectTransition::new(Duration::from_millis(ms))
        .ease(risuko_ease_out())
        .fade(0.0, 1.0)
        .slide_y(px(y), px(0.))
        .apply(el.relative(), id)
        .into_any_element()
}

pub fn page_swap<T: Copy + Eq + 'static>(
    id: &'static str,
    target: T,
    window: &mut Window,
    cx: &mut App,
) -> (T, f32, Pixels) {
    let (shown, p) = swap_content(id, target, |_| ease_transition(150), window, cx);
    (
        shown,
        p,
        px((1. - p) * if shown == target { 5. } else { -4. }),
    )
}

pub(super) fn swap_content<T: Copy + Eq + 'static>(
    id: &'static str,
    target: T,
    timing: impl FnOnce(bool) -> Transition,
    window: &mut Window,
    cx: &mut App,
) -> (T, f32) {
    let state = window.use_keyed_state(id, cx, |_, _| target);
    let shown = *state.read(cx);
    let entering = shown == target;
    let p = transition(
        (id, "opacity"),
        if entering { 1. } else { 0. },
        timing(entering),
        window,
        cx,
    );
    if !entering && p == 0. {
        state.update(cx, |s, _| *s = target);
        if cx.reduce_motion() {
            return (target, 1.);
        }
        window.request_animation_frame();
        return (target, 0.);
    }
    (shown, p)
}

pub fn glide_pill(
    id: impl Into<TransitionId>,
    target: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Pixels {
    smooth_px(id, target, 160, window, cx)
}

pub fn smooth_segment_frac(
    id: impl Into<TransitionId>,
    active_index: usize,
    count: usize,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let n = count.max(1) as f32;
    let target = (active_index.min(count.saturating_sub(1)) as f32) / n;
    smooth_f32(id, target, 160, window, cx)
}

#[allow(clippy::too_many_arguments)]
pub fn segmented_pill_overlay(
    id: impl Into<TransitionId>,
    active_index: usize,
    count: usize,
    rtl: bool,
    bg_color: Hsla,
    radius: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let n = count.max(1);
    let frac = smooth_segment_frac(id, active_index, n, window, cx);
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .w(relative(1.0 / n as f32))
        .when(!rtl, |el| el.left(relative(frac)))
        .when(rtl, |el| el.right(relative(frac)))
        .rounded(radius)
        .bg(bg_color)
}

pub fn smooth_px(
    id: impl Into<TransitionId>,
    target: Pixels,
    ms: u64,
    window: &mut Window,
    cx: &mut App,
) -> Pixels {
    transition(id, target, ease_transition(ms), window, cx)
}

pub fn smooth_f32(
    id: impl Into<TransitionId>,
    target: f32,
    ms: u64,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    transition(id, target, ease_transition(ms), window, cx)
}

pub(super) fn presence_timing(open: bool, enter_ms: u64, exit_ms: u64) -> Transition {
    if open {
        ease_transition(enter_ms)
    } else {
        Transition::new(Duration::from_millis(exit_ms)).ease(cubic_bezier(0.4, 0., 0.6, 1.))
    }
}

pub fn inline_presence(
    id: impl Into<TransitionId>,
    open: bool,
    enter_ms: u64,
    exit_ms: u64,
    window: &mut Window,
    cx: &mut App,
) -> PresenceSample {
    Presence::new(id, open)
        .transition(presence_timing(open, enter_ms, exit_ms))
        .sample(window, cx)
}

pub fn popover_presence(
    id: impl Into<TransitionId>,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> PresenceSample {
    inline_presence(id, open, 140, 100, window, cx)
}

pub fn overlay_opacity(id: &'static str, open: bool, window: &mut Window, cx: &mut App) -> f32 {
    0.8 * inline_presence(id, open, 150, 120, window, cx).progress
}

pub fn modal_presence(
    id: impl Into<TransitionId>,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> PresenceSample {
    inline_presence(id, open, 180, 140, window, cx)
}

pub fn sheet_presence(
    id: impl Into<TransitionId>,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> PresenceSample {
    inline_presence(id, open, 240, 160, window, cx)
}

pub fn pulsing_dot(
    dot: Div,
    id: impl Into<ElementId>,
    active_transfer: bool,
    cx: &App,
) -> gpui_kit::AnyElement {
    if !active_transfer || cx.reduce_motion() {
        return dot.into_any_element();
    }
    dot.with_animation(
        id,
        Animation::new(Duration::from_secs(2))
            .repeat_synced()
            .with_easing({
                let ease = cubic_bezier(0.42, 0., 0.58, 1.);
                move |p| 1. - 0.5 * ease(1. - (2. * p - 1.).abs())
            }),
        |el, delta| el.opacity(delta),
    )
    .into_any_element()
}

pub fn spinning_icon(
    icon: IconName,
    size: Pixels,
    color: Hsla,
    id: impl Into<ElementId>,
    cx: &App,
) -> gpui_kit::AnyElement {
    let base = Icon::new(icon).size(size).text_color(color);
    if cx.reduce_motion() {
        return base.into_any_element();
    }
    base.with_animation(
        id,
        Animation::new(Duration::from_millis(850)).repeat(),
        |ic, delta| ic.rotate(radians(delta * std::f32::consts::TAU)),
    )
    .into_any_element()
}
