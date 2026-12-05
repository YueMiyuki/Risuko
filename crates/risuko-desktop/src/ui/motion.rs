use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::animation::{cubic_bezier, EffectTransition};
use gpui_kit::base::motion::{transition, Presence, PresenceSample, Transition, TransitionId};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, pulsating_between, px, radians, relative, Animation, AnimationExt as _, App, Div,
    ElementId, Hsla, IntoElement, Pixels, Styled, Window,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnterPreset {
    PageEnter,
    TabEnter,
    TitleSwap,
    Fade,
    LogoPop,
    PromptIn,
    DialogEnter,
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
        EnterPreset::PageEnter => EffectTransition::new(Duration::from_millis(160))
            .ease(risuko_ease_out())
            .fade(0.0, 1.0)
            .slide_y(px(3.0), px(0.0)),
        EnterPreset::TabEnter => EffectTransition::new(Duration::from_millis(140))
            .ease(risuko_ease_out())
            .fade(0.0, 1.0)
            .slide_y(px(2.0), px(0.0)),
        EnterPreset::TitleSwap => EffectTransition::new(Duration::from_millis(140))
            .ease(risuko_ease_out())
            .fade(0.0, 1.0)
            .slide_y(px(2.0), px(0.0)),
        EnterPreset::Fade => EffectTransition::new(Duration::from_millis(130))
            .ease(risuko_ease_out())
            .fade(0.0, 1.0),
        EnterPreset::LogoPop => EffectTransition::new(Duration::from_millis(280))
            .ease(risuko_ease_logo())
            .fade(0.0, 1.0)
            .slide_y(px(5.0), px(0.0)),
        EnterPreset::PromptIn => EffectTransition::new(Duration::from_millis(160))
            .ease(risuko_ease_out())
            .fade(0.0, 1.0)
            .slide_y(px(-4.0), px(0.0)),
        EnterPreset::DialogEnter => EffectTransition::new(Duration::from_millis(160))
            .ease(risuko_ease_out())
            .fade(0.0, 1.0)
            .slide_y(px(6.0), px(0.0)),
    };
    effect.apply(el.relative(), id).into_any_element()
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

pub fn inline_presence(
    id: impl Into<TransitionId>,
    open: bool,
    enter_ms: u64,
    exit_ms: u64,
    window: &mut Window,
    cx: &mut App,
) -> PresenceSample {
    let ms = if open { enter_ms } else { exit_ms };
    Presence::new(id, open)
        .transition(ease_transition(ms))
        .sample(window, cx)
}

pub fn popover_presence(
    id: impl Into<TransitionId>,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> PresenceSample {
    inline_presence(id, open, 130, 90, window, cx)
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
    inline_presence(id, open, 220, 150, window, cx)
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
