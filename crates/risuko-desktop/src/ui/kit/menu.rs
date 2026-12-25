use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::base::ElementExt as _;
use gpui_kit::component::native_menu::NativeMenu;
use gpui_kit::{
    div, point, px, App, Bounds, IntoElement, ParentElement as _, Pixels, SharedString, Window,
};

use super::button::Btn;
use crate::shell::Command;

pub trait MenuItems: Sized {
    fn pick(self, label: impl Into<SharedString>, command: Command) -> Self;
    fn choice(self, label: impl Into<SharedString>, chosen: bool, command: Command) -> Self;
    fn pick_if(self, enabled: bool, label: impl Into<SharedString>, command: Command) -> Self;
}

impl MenuItems for NativeMenu {
    fn pick(self, label: impl Into<SharedString>, command: Command) -> Self {
        self.menu(label, Box::new(command))
    }

    fn choice(self, label: impl Into<SharedString>, chosen: bool, command: Command) -> Self {
        self.menu_with_check(label, chosen, Box::new(command))
    }

    fn pick_if(self, enabled: bool, label: impl Into<SharedString>, command: Command) -> Self {
        self.menu_with_disabled(label, !enabled, Box::new(command))
    }
}

pub fn menu_button(
    btn: Btn,
    build: impl Fn(&mut Window, &mut App) -> NativeMenu + 'static,
) -> impl IntoElement {
    let place: Rc<Cell<Bounds<Pixels>>> = Rc::default();
    let seen = place.clone();
    div()
        .on_prepaint(move |bounds, _, _| seen.set(bounds))
        .child(btn.on_click(move |_, window, cx| {
            let bounds = place.get();
            let below = point(bounds.left(), bounds.bottom() + px(4.));
            build(window, cx).show(below, window, cx);
        }))
}
