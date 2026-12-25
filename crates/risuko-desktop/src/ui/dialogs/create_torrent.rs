use gpui_kit::{App, Window};

pub fn open(_: &mut Window, _: &mut App) {}

pub fn is_open(_: &Window, _: &App) -> bool {
    false
}
