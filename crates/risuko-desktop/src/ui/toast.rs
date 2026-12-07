use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::base::animation::cubic_bezier;
use gpui_kit::base::{
    LogicalStyledExt as _, Toast, ToastManager, ToastMotion, ToastOptions, ToastStack,
    ToastStackState, ToastTransitionStatus,
};
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, hsla, px, relative, rgb, Anchor, Animation, AnimationExt as _, App, AppContext as _,
    BoxShadow, Context, Entity, FocusHandle, Global, InteractiveElement as _, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Render,
    Role, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window,
};

use super::motion::spinning_icon;
use super::theme::RisukoPalette;

const UPDATE_TOAST: u64 = 1;

#[derive(Clone, Copy)]
pub(super) enum Tone {
    Success,
    Info,
    Warning,
    Error,
}

impl Tone {
    pub(super) fn msg(self, text: String, cx: &mut App) {
        self.msg_for(text, 3, cx);
    }
    pub(super) fn msg_for(self, text: String, seconds: u64, cx: &mut App) {
        self.send(text, Some(Duration::from_secs(seconds)), cx);
    }

    pub(super) fn show(self, text: String, cx: &mut App) {
        self.send(text, None, cx);
    }

    fn send(self, text: String, queued: Option<Duration>, cx: &mut App) {
        let Some(host) = cx.try_global::<Destination>().map(|d| d.0.clone()) else {
            return;
        };
        let _ = host.update(cx, |host, cx| {
            let card = Card {
                tone: self,
                text,
                action: None,
            };
            let now = cx.background_executor().now();
            if let Some(duration) = queued {
                if host.pending.len() == 5 {
                    host.pending.pop_front();
                }
                host.pending.push_back((card, duration));
                host.flush(now);
            } else {
                host.insert(card, Duration::from_secs(4), now);
            }
            host.wake(cx);
        });
    }

    fn style(self, dark: bool) -> (IconName, u32, u32, u32) {
        match (self, dark) {
            (Self::Success, false) => (IconName::CircleCheck, 0xecfdf3, 0xbffcd9, 0x008a2e),
            (Self::Success, true) => (IconName::CircleCheck, 0x001f0f, 0x003d1c, 0x59f3a6),
            (Self::Info, false) => (IconName::Info, 0xf0f8ff, 0xdde7fd, 0x0973dc),
            (Self::Info, true) => (IconName::Info, 0x000d1f, 0x19233e, 0x5896f3),
            (Self::Warning, false) => (IconName::TriangleAlert, 0xfffcf0, 0xfbeeb1, 0xdc7609),
            (Self::Warning, true) => (IconName::TriangleAlert, 0x1d1f00, 0x2e2e00, 0xf3cf58),
            (Self::Error, false) => (IconName::OctagonX, 0xfff0f0, 0xffe0e1, 0xe60000),
            (Self::Error, true) => (IconName::OctagonX, 0x2d0607, 0x4d0408, 0xff9ea1),
        }
    }
}

type Action = (String, Rc<dyn Fn(&mut App)>);
struct Card {
    tone: Tone,
    text: String,
    action: Option<Action>,
}
struct Destination(WeakEntity<ToastHost>);
impl Global for Destination {}

pub(super) struct ToastHost {
    cards: ToastManager<u64, Card>,
    pending: VecDeque<(Card, Duration)>,
    slots: Vec<Instant>,
    stack: ToastStackState,
    focus: FocusHandle,
    previous_focus: Option<FocusHandle>,
    next_id: u64,
    clock: bool,
    countdown: Option<String>,
    update_progress: Option<String>,
    drag: Option<(u64, Pixels, Instant)>,
    drag_offset: Pixels,
    hidden: bool,
}

impl ToastHost {
    pub(super) fn mount(window: &mut Window, cx: &mut App) -> Entity<Self> {
        let host = cx.new(|cx| {
            cx.observe_window_visibility(window, |host: &mut Self, visibility, _, cx| {
                let now = cx.background_executor().now();
                host.cards.advance(now, host.paused());
                host.hidden = !visibility.is_visible();
                host.wake(cx);
            })
            .detach();
            Self {
                cards: ToastManager::new(ToastMotion {
                    duration: Duration::ZERO,
                    ..ToastMotion::sonner()
                }),
                pending: VecDeque::new(),
                slots: Vec::new(),
                stack: Default::default(),
                focus: cx.focus_handle(),
                previous_focus: None,
                next_id: UPDATE_TOAST + 1,
                clock: false,
                countdown: None,
                update_progress: None,
                drag: None,
                drag_offset: px(0.),
                hidden: !window.is_visible(),
            }
        });
        cx.set_global(Destination(host.downgrade()));
        host
    }

    fn paused(&self) -> bool {
        self.hidden || self.stack.is_expanded() || self.drag.is_some()
    }

    fn push(&mut self, id: u64, card: Card, timeout: Option<Duration>, now: Instant) {
        self.cards.push(id, card, ToastOptions { timeout }, now);
        self.cards.advance(now, self.paused());
    }

    fn insert(&mut self, card: Card, timeout: Duration, now: Instant) {
        let id = self.next_id;
        self.next_id += 1;
        self.push(id, card, Some(timeout), now);
    }

    fn flush(&mut self, now: Instant) {
        self.slots.retain(|end| *end > now);
        while self.slots.len() < 5 {
            let Some((card, duration)) = self.pending.pop_front() else {
                break;
            };
            self.insert(card, duration, now);
            self.slots.push(now + duration);
        }
    }

    pub(super) fn error_action(
        &mut self,
        text: String,
        seconds: u64,
        action: Option<Action>,
        cx: &mut Context<Self>,
    ) {
        self.insert(
            Card {
                tone: Tone::Error,
                text,
                action,
            },
            Duration::from_secs(seconds),
            cx.background_executor().now(),
        );
        self.wake(cx);
    }

    pub(super) fn countdown(
        &mut self,
        text: Option<String>,
        cancel: Action,
        cx: &mut Context<Self>,
    ) {
        let now = cx.background_executor().now();
        if text.is_some() && self.countdown.is_none() {
            self.push(
                0,
                Card {
                    tone: Tone::Warning,
                    text: text.clone().unwrap_or_default(),
                    action: Some(cancel),
                },
                None,
                now,
            );
        } else if text.is_none() {
            self.cards.dismiss(&0, now);
        }
        self.countdown = text;
        self.wake(cx);
    }

    pub(super) fn update_download(
        &mut self,
        text: String,
        finished: Option<Tone>,
        cx: &mut Context<Self>,
    ) {
        if finished.is_some() || self.update_progress.is_none() {
            self.push(
                UPDATE_TOAST,
                Card {
                    tone: finished.unwrap_or(Tone::Info),
                    text: text.clone(),
                    action: None,
                },
                finished.map(|_| Duration::from_secs(6)),
                cx.background_executor().now(),
            );
        }
        self.update_progress = finished.is_none().then_some(text);
        self.wake(cx);
    }

    fn needs_clock(&self) -> bool {
        !self.pending.is_empty()
            || self.cards.iter().any(|(id, _, phase)| {
                let persistent =
                    *id == 0 || (*id == UPDATE_TOAST && self.update_progress.is_some());
                !persistent || phase != ToastTransitionStatus::Present
            })
    }

    fn wake(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        if self.clock || !self.needs_clock() {
            return;
        }
        self.clock = true;
        cx.spawn(async move |host, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(25))
                .await;
            if !matches!(
                host.update(cx, |h, cx| {
                    let now = cx.background_executor().now();
                    let changed = h.cards.advance(now, h.paused()).changed;
                    let waiting = h.pending.len();
                    h.flush(now);
                    if h.cards.is_empty() {
                        h.stack = Default::default();
                        h.drag = None;
                    }
                    if changed || waiting != h.pending.len() {
                        cx.notify();
                    }
                    h.clock = h.needs_clock();
                    h.clock
                }),
                Ok(true)
            ) {
                break;
            }
        })
        .detach();
    }

    pub(super) fn key(
        &mut self,
        key: &str,
        alt: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if alt && key.eq_ignore_ascii_case("t") && !self.cards.is_empty() {
            if !self.focus.contains_focused(window, cx) {
                self.previous_focus = window.focused(cx);
            }
            self.focus.focus(window, cx);
        } else if key.eq_ignore_ascii_case("escape") && self.focus.contains_focused(window, cx) {
            if let Some(focus) = self.previous_focus.take() {
                focus.focus(window, cx);
            } else {
                window.blur(cx);
            }
        } else {
            return false;
        }
        cx.notify();
        true
    }

    fn release(&mut self, id: u64, y: Pixels, cx: &mut Context<Self>) {
        let Some((active, start, time)) = self.drag else {
            return;
        };
        if active != id {
            return;
        }
        let now = cx.background_executor().now();
        let distance = f32::from(start - y);
        if distance >= 45.
            || (distance > 1. && distance > now.duration_since(time).as_secs_f32() * 110.)
        {
            self.cards.dismiss(&id, now);
        }
        self.drag = None;
        self.drag_offset = px(0.);
        self.wake(cx);
    }
}

impl Render for ToastHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = window.viewport_size().width;
        let narrow = width <= px(600.);
        let width = if narrow {
            (width - px(32.)).max(px(0.))
        } else {
            px(356.)
        };
        let palette = RisukoPalette::current(cx);
        let mut stack = ToastStack::new("toast-stack", self.stack.clone())
            .focus_handle(self.focus.clone())
            .placement(Anchor::TopCenter)
            .w(width);
        let front = self.cards.iter().next_back().map(|(id, _, _)| *id);
        for (&id, data, phase) in self.cards.visible(3) {
            let (icon, bg, border, ink) = data.tone.style(palette.is_dark);
            let closing = phase == ToastTransitionStatus::Ending;
            let loading = id == UPDATE_TOAST && self.update_progress.is_some();
            let text = match id {
                0 => self.countdown.as_ref(),
                UPDATE_TOAST => self.update_progress.as_ref(),
                _ => None,
            }
            .unwrap_or(&data.text);
            let hidden = front != Some(id) && !self.stack.is_expanded();
            let message = div().min_w_0().flex_1().child(text.clone());
            let mut body = h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(px(6.))
                .opacity(if hidden { 0. } else { 1. })
                .child(if loading {
                    spinning_icon(
                        IconName::RefreshCw,
                        px(16.),
                        rgb(ink).into(),
                        "update-download-spin",
                        cx,
                    )
                } else {
                    Icon::new(icon)
                        .size(px(16.))
                        .flex_shrink_0()
                        .into_any_element()
                });
            let mut content = v_flex().flex_1().min_w_0().items_start().child(message);
            if let Some((label, action)) = &data.action {
                let action = action.clone();
                let button = div()
                    .id(("toast-action", id))
                    .role(Role::Button)
                    .focusable()
                    .tab_stop(true)
                    .flex()
                    .items_center()
                    .h(px(24.))
                    .flex_shrink_0()
                    .px(px(8.))
                    .rounded(px(4.))
                    .bg(palette.text_1)
                    .text_color(palette.popover)
                    .text_size(px(12.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |host, _, _, cx| {
                        cx.stop_propagation();
                        if host.cards.dismiss(&id, cx.background_executor().now()) {
                            action(cx);
                            host.wake(cx);
                        }
                    }))
                    .child(label.clone());
                if id == 0 {
                    body = body.child(content).child(button);
                } else {
                    content = content.child(div().mt(px(8.)).child(button));
                    body = body.child(content);
                }
            } else {
                body = body.child(content);
            }
            let offset = if self.drag.is_some_and(|(active, _, _)| active == id) {
                self.drag_offset
            } else {
                px(0.)
            };
            let card = Toast::new(("toast", id))
                .relative()
                .top(offset)
                .occlude()
                .transition_status(phase)
                .w_full()
                .p(px(16.))
                .rounded(px(8.))
                .bg(rgb(bg))
                .border_1()
                .border_color(rgb(border))
                .text_color(rgb(ink))
                .text_size(px(13.))
                .font_medium()
                .line_height(px(19.5))
                .shadow(vec![
                    BoxShadow::new(px(0.), px(4.), hsla(0., 0., 0., 0.1)).blur_radius(px(6.))
                ])
                .child(body)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |h, ev: &MouseDownEvent, _, cx| {
                        h.drag = Some((id, ev.position.y, cx.background_executor().now()));
                    }),
                )
                .on_mouse_move(cx.listener(move |h, ev: &MouseMoveEvent, _, cx| {
                    if let Some((active, start, _)) = h.drag {
                        if id == active {
                            h.drag_offset = (ev.position.y - start).min(px(0.));
                            cx.notify();
                        }
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |h, ev: &MouseUpEvent, _, cx| {
                        h.release(id, ev.position.y, cx)
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(move |h, ev: &MouseUpEvent, _, cx| {
                        h.release(id, ev.position.y, cx)
                    }),
                );
            let card = if cx.reduce_motion() {
                card.into_any_element()
            } else {
                div()
                    .relative()
                    .child(card)
                    .with_animation(
                        (if closing { "toast-exit" } else { "toast-enter" }, id),
                        Animation::new(if closing {
                            Duration::from_millis(200)
                        } else {
                            Duration::from_millis(400)
                        })
                        .with_easing(cubic_bezier(0.25, 0.1, 0.25, 1.)),
                        move |el, t| {
                            let t = if closing { 1. - t } else { t };
                            el.opacity(t).top(relative(t - 1.))
                        },
                    )
                    .into_any_element()
            };
            stack = stack.item(id, card);
        }
        div()
            .absolute()
            .top(px(if narrow { 16. } else { 24. }))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .when(!self.cards.is_empty(), |el| el.child(stack))
    }
}
