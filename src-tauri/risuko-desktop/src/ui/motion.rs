use std::time::Duration;

use gpui_kit::base::animation::{cubic_bezier, EffectTransition};
use gpui_kit::base::motion::{spring, transition, Presence, PresenceSample, Spring, Transition};
use gpui_kit::{
    pulsating_between, px, Animation, AnimationExt as _, App, Div, ElementId, IntoElement, Pixels,
    Styled, Window,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnterPreset {
    FadeInUp,
    FadeInDown,
    Fade,
    LogoPop,
    PromptIn,
}

pub fn risuko_ease_out() -> impl Fn(f32) -> f32 + 'static {
    cubic_bezier(0.25, 1.0, 0.5, 1.0)
}

pub fn risuko_ease_logo() -> impl Fn(f32) -> f32 + 'static {
    cubic_bezier(0.16, 1.0, 0.3, 1.0)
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
    let effect = match preset {
        EnterPreset::FadeInUp => EffectTransition::new(Duration::from_millis(200))
            .ease(risuko_ease_out())
            .fade(0.0, 1.0)
            .slide_y(px(4.0), px(0.0)),
        EnterPreset::FadeInDown => EffectTransition::new(Duration::from_millis(200))
            .ease(risuko_ease_out())
            .fade(0.0, 1.0)
            .slide_y(px(-4.0), px(0.0)),
        EnterPreset::Fade => EffectTransition::new(Duration::from_millis(150))
            .ease(risuko_ease_out())
            .fade(0.0, 1.0),
        EnterPreset::LogoPop => EffectTransition::new(Duration::from_millis(320))
            .ease(risuko_ease_logo())
            .fade(0.0, 1.0)
            .slide_y(px(6.0), px(0.0)),
        EnterPreset::PromptIn => EffectTransition::new(Duration::from_millis(160))
            .ease(risuko_ease_out())
            .fade(0.0, 1.0)
            .slide_y(px(-4.0), px(0.0)),
    };
    effect.apply(el.relative(), id).into_any_element()
}

pub fn spring_pill(
    id: impl Into<gpui_kit::base::motion::TransitionId>,
    target: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Pixels {
    let val = spring(
        id,
        f32::from(target),
        Spring::new(Duration::from_millis(240))
            .with_damping(0.9)
            .with_epsilon(0.4),
        window,
        cx,
    );
    px(val)
}

pub fn smooth_px(
    id: impl Into<gpui_kit::base::motion::TransitionId>,
    target: Pixels,
    ms: u64,
    window: &mut Window,
    cx: &mut App,
) -> Pixels {
    transition(id, target, ease_transition(ms), window, cx)
}

pub fn smooth_f32(
    id: impl Into<gpui_kit::base::motion::TransitionId>,
    target: f32,
    ms: u64,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    transition(id, target, ease_transition(ms), window, cx)
}

pub fn modal_presence(
    id: impl Into<gpui_kit::base::motion::TransitionId>,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> PresenceSample {
    let ms = if open { 180 } else { 140 };
    Presence::new(id, open)
        .transition(ease_transition(ms))
        .sample(window, cx)
}

pub fn sheet_presence(
    id: impl Into<gpui_kit::base::motion::TransitionId>,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> PresenceSample {
    let ms = if open { 240 } else { 160 };
    Presence::new(id, open)
        .transition(ease_transition(ms))
        .sample(window, cx)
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
        Animation::new(Duration::from_millis(1800))
            .repeat_synced()
            .with_easing(pulsating_between(0.45, 1.0)),
        |el, delta| el.opacity(delta),
    )
    .into_any_element()
}
