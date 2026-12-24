use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::animation::{cubic_bezier, EffectTransition};
use gpui_kit::base::motion::{transition, Presence, PresenceSample, Transition, TransitionId};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, radians, relative, size, svg, Animation, AnimationExt as _, AnyElement, App,
    AvailableSpace, Bounds, ContentMask, Display, Div, Easing, Element, ElementId, FlexDirection,
    GlobalElementId, Hsla, InspectorElementId, IntoElement, LayoutId, ParentElement as _, Pixels,
    Style, Styled, TimedTransformation, Transformation, Window,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnterPreset {
    TabEnter,
    HeaderEnter,
    Fade,
    PromptIn,
    FlyoutIn,
    SlideLeft,
    SlideRight,
}

pub fn directional_icon(icon: IconName, rtl: bool) -> IconName {
    if !rtl {
        return icon;
    }
    if icon == IconName::ChevronRight {
        IconName::ChevronLeft
    } else if icon == IconName::ChevronLeft {
        IconName::ChevronRight
    } else if icon == IconName::ArrowRight {
        IconName::ArrowLeft
    } else if icon == IconName::ArrowLeft {
        IconName::ArrowRight
    } else {
        icon
    }
}

pub fn rtl_icon(icon: IconName, rtl: bool) -> Icon {
    let mapped = directional_icon(icon, rtl);
    let ic = Icon::new(mapped);
    let has_a_side = matches!(
        icon,
        IconName::ExternalLink
            | IconName::LogIn
            | IconName::LayoutList
            | IconName::ListChecks
            | IconName::FolderTree
    );
    if rtl && has_a_side {
        ic.transform(Transformation::scale(size(-1.0, 1.0)))
    } else {
        ic
    }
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
    let (ms, x, y) = match preset {
        EnterPreset::TabEnter => (200, 0., 5.),
        EnterPreset::HeaderEnter => (180, 0., -5.),
        EnterPreset::Fade => (150, 0., 0.),
        EnterPreset::PromptIn => (160, 0., -6.),
        EnterPreset::FlyoutIn => (180, 0., -6.),
        EnterPreset::SlideLeft => (240, 16., 0.),
        EnterPreset::SlideRight => (240, -16., 0.),
    };
    let is_slide = matches!(preset, EnterPreset::SlideLeft | EnterPreset::SlideRight);
    let mut anim = EffectTransition::new(Duration::from_millis(ms))
        .ease(if is_slide {
            cubic_bezier(0.22, 0.61, 0.36, 1.0)
        } else {
            cubic_bezier(0.25, 1.0, 0.5, 1.0)
        })
        .fade(0.0, 1.0);
    if x != 0. {
        anim = anim.slide_x(px(x), px(0.));
    }
    if y != 0. {
        anim = anim.slide_y(px(y), px(0.));
    }
    anim.apply(el.relative(), id).into_any_element()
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

pub fn segmented_pill_overlay(
    id: impl Into<TransitionId>,
    active_index: usize,
    count: usize,
    rtl: bool,
    bg_color: Hsla,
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

const DOT_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8"><circle cx="4" cy="4" r="4"/></svg>"#;

pub fn pulsing_dot(color: Hsla, active_transfer: bool, cx: &App) -> gpui_kit::AnyElement {
    if !active_transfer || cx.reduce_motion() {
        return div()
            .size(px(8.))
            .rounded_full()
            .flex_shrink_0()
            .bg(color)
            .into_any_element();
    }
    // A timed SVG moves in the built scene, so the pulse never re-renders the window
    svg()
        .data(DOT_SVG)
        .size(px(8.))
        .flex_shrink_0()
        .text_color(color)
        .with_timed_transformation(
            TimedTransformation::new(Duration::from_secs(2))
                .from(Transformation::alpha(1.0))
                .to(Transformation::alpha(0.5))
                .alternate()
                .with_alpha_easing(Easing::EaseInOut)
                .with_max_fps(20.),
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
    // 22 steps per turn stays under 30 frames a second, and the shared clock lines up every spinner
    base.with_animation(
        id,
        Animation::new(Duration::from_millis(750))
            .repeat_synced()
            .with_steps(22),
        |ic, delta| ic.rotate(radians(delta * std::f32::consts::TAU)),
    )
    .into_any_element()
}

pub struct SmoothHeight {
    id: ElementId,
    ms: u64,
    child: AnyElement,
}

#[derive(Clone, Copy, Default)]
struct SmoothHeightState {
    measured: Option<Pixels>,
}

impl SmoothHeight {
    pub fn new(id: impl Into<ElementId>, ms: u64, child: impl IntoElement) -> Self {
        Self {
            id: id.into(),
            ms,
            child: div()
                .w_full()
                .flex()
                .flex_col()
                .child(child)
                .into_any_element(),
        }
    }
}

impl Element for SmoothHeight {
    type RequestLayoutState = Option<(Pixels, Pixels)>;
    type PrepaintState = bool;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            flex_shrink: 0.0,
            ..Style::default()
        };
        style.size.width = relative(1.0).into();
        if cx.reduce_motion() {
            let child_id = self.child.request_layout(window, cx);
            return (window.request_layout(style, [child_id], cx), None);
        }
        let measured = global_id.and_then(|gid| {
            window.with_element_state(gid, |state: Option<SmoothHeightState>, _| {
                let state = state.unwrap_or_default();
                (state.measured, state)
            })
        });
        let Some(target) = measured else {
            let child_id = self.child.request_layout(window, cx);
            return (window.request_layout(style, [child_id], cx), None);
        };
        let current = smooth_px((self.id.clone(), "h"), target, self.ms, window, cx);
        style.size.height = current.into();
        (
            window.request_layout(style, None, cx),
            Some((current, target)),
        )
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        mode: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        match *mode {
            None => {
                self.child.prepaint(window, cx);
                if !cx.reduce_motion() {
                    let h = bounds.size.height;
                    let _ = smooth_px((self.id.clone(), "h"), h, self.ms, window, cx);
                    if let Some(gid) = global_id {
                        window.with_element_state(gid, |state: Option<SmoothHeightState>, _| {
                            let mut state = state.unwrap_or_default();
                            state.measured = Some(h);
                            ((), state)
                        });
                    }
                }
                false
            }
            Some((current, target)) => {
                let measured = self.child.layout_as_root(
                    size(
                        AvailableSpace::Definite(bounds.size.width),
                        AvailableSpace::MinContent,
                    ),
                    window,
                    cx,
                );
                let changed = (f32::from(measured.height) - f32::from(target)).abs() > 0.5;
                if changed {
                    if let Some(gid) = global_id {
                        window.with_element_state(gid, |state: Option<SmoothHeightState>, _| {
                            let mut state = state.unwrap_or_default();
                            state.measured = Some(measured.height);
                            ((), state)
                        });
                    }
                    let _ = smooth_px((self.id.clone(), "h"), measured.height, self.ms, window, cx);
                    window.request_animation_frame();
                }
                let clip = changed || (f32::from(current) - f32::from(measured.height)).abs() > 0.5;
                if clip {
                    window.with_content_mask(Some(ContentMask { bounds }), |window| {
                        self.child.prepaint_at(bounds.origin, window, cx);
                    });
                } else {
                    self.child.prepaint_at(bounds.origin, window, cx);
                }
                clip
            }
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        clip: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if *clip {
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                self.child.paint(window, cx);
            });
        } else {
            self.child.paint(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui_kit::{Context, Entity, Render, TestAppContext, VisualTestContext};

    use super::*;
    use crate::ui::theme::RisukoPalette;
    use crate::ui::widgets::smooth_progress_bar;

    #[derive(Clone, Copy)]
    enum Moving {
        Dot,
        Spinners,
        Bar(f32),
    }

    struct Probe {
        moving: Moving,
        renders: Rc<Cell<usize>>,
    }

    impl Render for Probe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            let spinner =
                |id| spinning_icon(IconName::LoaderCircle, px(12.), gpui_kit::red(), id, cx);
            match self.moving {
                Moving::Dot => div().child(pulsing_dot(gpui_kit::red(), true, cx)),
                Moving::Spinners => div().child(spinner("first")).child(spinner("second")),
                Moving::Bar(frac) => div().child(smooth_progress_bar(
                    "bar".into(),
                    frac,
                    gpui_kit::red(),
                    4.,
                    RisukoPalette::current(cx),
                    window,
                    cx,
                )),
            }
        }
    }

    fn mount(
        cx: &mut TestAppContext,
        moving: Moving,
    ) -> (Entity<Probe>, Rc<Cell<usize>>, &mut VisualTestContext) {
        cx.update(gpui_kit::init);
        let renders = Rc::new(Cell::new(0));
        let counter = renders.clone();
        let (view, cx) = cx.add_window_view(move |_, _| Probe {
            moving,
            renders: counter,
        });
        cx.run_until_parked();
        (view, renders, cx)
    }

    fn renders_in_one_second_at_120hz(renders: &Cell<usize>, cx: &mut VisualTestContext) -> usize {
        let mounted = renders.get();
        for _ in 0..120 {
            cx.executor().advance_clock(Duration::from_micros(8_333));
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
        }
        renders.get() - mounted
    }

    #[gpui_kit::test]
    fn the_pulsing_dot_never_renders_its_view_again(cx: &mut TestAppContext) {
        let (_, renders, cx) = mount(cx, Moving::Dot);
        assert_eq!(renders_in_one_second_at_120hz(&renders, cx), 0);
    }

    #[gpui_kit::test]
    fn spinners_share_at_most_thirty_frames_a_second(cx: &mut TestAppContext) {
        let (_, renders, cx) = mount(cx, Moving::Spinners);
        let renders = renders_in_one_second_at_120hz(&renders, cx);
        assert!((20..=30).contains(&renders), "{renders} renders");
    }

    #[gpui_kit::test]
    fn a_progress_bar_moves_in_a_few_steps_and_only_when_it_shows(cx: &mut TestAppContext) {
        let (view, renders, cx) = mount(cx, Moving::Bar(0.2));
        assert_eq!(renders_in_one_second_at_120hz(&renders, cx), 0);
        for (frac, expected) in [(0.6, 3..=8), (0.600_01, 1..=1), (0.8, 3..=8)] {
            let before = renders.get();
            view.update(cx, |probe, cx| {
                probe.moving = Moving::Bar(frac);
                cx.notify();
            });
            cx.run_until_parked();
            let first = renders.get() - before;
            let renders = first + renders_in_one_second_at_120hz(&renders, cx);
            assert!(expected.contains(&renders), "{frac}: {renders} renders");
        }
    }
}
