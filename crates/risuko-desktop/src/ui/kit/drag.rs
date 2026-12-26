use gpui_kit::{
    div, App, InteractiveElement as _, MouseButton, MouseMoveEvent, Stateful,
    StatefulInteractiveElement as _, Window, WindowControlArea,
};

// A part of the window that moves it. Windows takes every press on it, also those on what is inside
pub fn drag_area(id: &'static str, window: &mut Window, cx: &mut App) -> Stateful<gpui_kit::Div> {
    let area = div().id(id);
    if cfg!(target_os = "windows") {
        return area.window_control_area(WindowControlArea::Drag);
    }
    let is_held = window.use_keyed_state((id, 0_usize), cx, |_, _| false);
    let moved = is_held.clone();
    area.on_mouse_down(MouseButton::Left, move |_, window, cx| {
        let is_free = !window.default_prevented();
        is_held.update(cx, |is_held, _| *is_held = is_free);
    })
    .on_mouse_move(move |event: &MouseMoveEvent, window, cx| {
        let is_held = moved.update(cx, |is_held, _| std::mem::take(is_held));
        if is_held && event.pressed_button == Some(MouseButton::Left) {
            window.start_window_move();
        }
    })
    .on_click(|event, window, _| {
        if event.click_count() != 2 {
            return;
        }
        if cfg!(target_os = "macos") {
            window.titlebar_double_click();
        } else {
            window.zoom_window();
        }
    })
}
