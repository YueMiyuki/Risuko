use std::collections::VecDeque;
use std::rc::Rc;

use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::{
    div, hsla, px, AnyView, App, AppContext as _, Context, DismissEvent, Entity, EntityId,
    EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
    Subscription, TestSupportExt as _, WeakFocusHandle, Window,
};

use super::field::is_composing;
use super::motion::presence;
use crate::ui::shared::{attach_to_window, part_of_window};
use crate::ui::spacing::inset;
use crate::ui::theme::Palette;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leave {
    Escape,
    Outside,
}

pub trait Dialog: Render + Focusable + EventEmitter<DismissEvent> + Sized {
    fn leave(&mut self, _how: Leave, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
}

type OnLeave = Rc<dyn Fn(Leave, &mut Window, &mut App)>;
type OnConfirm = Rc<dyn Fn(&mut Window, &mut App)>;

struct Open {
    view: AnyView,
    focus: FocusHandle,
    before: Option<WeakFocusHandle>,
    leave: OnLeave,
    confirm: OnConfirm,
    _dismissed: Subscription,
}

pub struct Modals {
    stack: Vec<Open>,
    waiting: VecDeque<Open>,
    last_shown: Option<AnyView>,
    focus: FocusHandle,
}

impl Modals {
    pub fn attach(window: &Window, cx: &mut App) -> Entity<Self> {
        let modals = cx.new(|cx| Self {
            stack: Vec::new(),
            waiting: VecDeque::new(),
            last_shown: None,
            focus: cx.focus_handle(),
        });
        attach_to_window(&modals, window, cx);
        modals
    }

    pub fn is_open(&self) -> bool {
        !self.stack.is_empty()
    }

    fn show(&mut self, mut open: Open, window: &mut Window, cx: &mut Context<Self>) {
        open.before = window.focused(cx).map(|focus| focus.downgrade());
        open.focus.focus(window, cx);
        self.stack.push(open);
        cx.notify();
    }

    fn dismissed(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let is_other = |open: &Open| open.view.entity_id() != id;
        self.waiting.retain(is_other);
        let Some(index) = self.stack.iter().position(|open| !is_other(open)) else {
            return;
        };
        let closed = self.stack.remove(index);
        if index == self.stack.len() {
            if let Some(before) = closed.before.and_then(|before| before.upgrade()) {
                before.focus(window, cx);
            }
        }
        if self.stack.is_empty() {
            if let Some(next) = self.waiting.pop_front() {
                self.show(next, window, cx);
            }
        }
        cx.notify();
    }
}

fn wrap<D: Dialog>(
    dialog: &Entity<D>,
    modals: &Entity<Modals>,
    window: &mut Window,
    cx: &mut App,
) -> Open {
    let (leaving, confirming) = (dialog.downgrade(), dialog.downgrade());
    let modals = modals.downgrade();
    Open {
        view: dialog.clone().into(),
        focus: dialog.focus_handle(cx),
        before: None,
        leave: Rc::new(move |how, window, cx| {
            let _ = leaving.update(cx, |dialog, cx| dialog.leave(how, window, cx));
        }),
        confirm: Rc::new(move |window, cx| {
            let _ = confirming.update(cx, |dialog, cx| dialog.confirm(window, cx));
        }),
        _dismissed: window.subscribe(dialog, cx, move |dialog, _: &DismissEvent, window, cx| {
            let _ = modals.update(cx, |modals, cx| {
                modals.dismissed(dialog.entity_id(), window, cx);
            });
        }),
    }
}

pub fn open<D: Dialog>(dialog: &Entity<D>, window: &mut Window, cx: &mut App) {
    if let Some(modals) = part_of_window::<Modals>(window, cx) {
        let open = wrap(dialog, &modals, window, cx);
        modals.update(cx, |modals, cx| modals.show(open, window, cx));
    }
}

pub fn open_when_free<D: Dialog>(dialog: &Entity<D>, window: &mut Window, cx: &mut App) {
    let Some(modals) = part_of_window::<Modals>(window, cx) else {
        return;
    };
    let open = wrap(dialog, &modals, window, cx);
    modals.update(cx, |modals, cx| {
        if modals.is_open() {
            modals.waiting.push_back(open);
        } else {
            modals.show(open, window, cx);
        }
    });
}

pub fn is_open(window: &Window, cx: &App) -> bool {
    part_of_window::<Modals>(window, cx).is_some_and(|modals| modals.read(cx).is_open())
}

// A dialog of this kind is shown or waits for its turn
pub fn holds<D: Dialog>(window: &Window, cx: &App) -> bool {
    part_of_window::<Modals>(window, cx).is_some_and(|modals| {
        let modals = modals.read(cx);
        let mut all = modals.stack.iter().chain(&modals.waiting);
        all.any(|open| open.view.clone().downcast::<D>().is_ok())
    })
}

// The open dialog of this kind, brought to the front
pub fn raise<D: Dialog>(window: &mut Window, cx: &mut App) -> Option<Entity<D>> {
    raise_if(|_: &D| true, window, cx)
}

pub fn raise_if<D: Dialog>(
    is_meant: impl Fn(&D) -> bool,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<D>> {
    let modals = part_of_window::<Modals>(window, cx)?;
    modals.update(cx, |modals, cx| {
        let as_kind = |open: &Open| open.view.clone().downcast::<D>().ok();
        let index = modals.stack.iter().position(|open| {
            let dialog = as_kind(open);
            dialog.is_some_and(|dialog| is_meant(dialog.read(cx)))
        })?;
        let open = modals.stack.remove(index);
        let dialog = as_kind(&open);
        open.focus.focus(window, cx);
        modals.stack.push(open);
        cx.notify();
        dialog
    })
}

impl Render for Modals {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let top = self.stack.last();
        let is_open = top.is_some();
        let answers = top.map(|open| (open.leave.clone(), open.confirm.clone()));
        if let Some(open) = top {
            self.last_shown = Some(open.view.clone());
        }
        let shown = presence("modal", is_open, window, cx);
        let Some((shown, view)) = shown.zip(self.last_shown.clone()) else {
            self.last_shown = None;
            return div().into_any_element();
        };
        let shade = if Palette::current(cx).is_dark {
            0.5
        } else {
            0.28
        };
        let backdrop = div()
            .id("workspace-modal-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p(inset::PAGE)
            .bg(hsla(0., 0., 0., shade * shown));
        let card = div()
            .id("workspace-modal-card")
            .relative()
            .flex()
            .flex_col()
            .max_w_full()
            .max_h_full()
            .top(px((1. - shown) * 6.))
            .opacity(shown)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(view);
        let Some((leave, confirm)) = answers else {
            return backdrop.child(card).into_any_element();
        };
        let leave_by_key = leave.clone();
        let dialog = top.map(|open| open.focus.clone());
        let trap = self.focus.clone();
        backdrop
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| leave(Leave::Outside, window, cx))
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if is_composing(window, cx) {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "escape" => leave_by_key(Leave::Escape, window, cx),
                    "enter" => {
                        // On a checkbox or a list the key is for that control alone
                        let is_free = trap.is_focused(window)
                            || dialog
                                .as_ref()
                                .is_some_and(|focus| focus.is_focused(window))
                            || window.focused_input(cx).is_some();
                        if is_free {
                            confirm(window, cx);
                        }
                    }
                    _ => return,
                }
                cx.stop_propagation();
            })
            .child(card.focus_trap("modal-focus", &self.focus))
            .test_support()
            .into_any_element()
    }
}
