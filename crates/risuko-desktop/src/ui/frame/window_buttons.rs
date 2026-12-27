use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::{
    px, App, InteractiveElement as _, IntoElement, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled as _, Window, WindowControlArea,
};

use crate::shell::Command;
use crate::ui::kit::icon;
use crate::ui::shared::{prefs, tr};
use crate::ui::theme::Palette;

struct Spec {
    id: &'static str,
    label: &'static str,
    mark: IconName,
    area: WindowControlArea,
    act: fn(&mut Window, &mut App),
}

fn close(_: &mut Window, cx: &mut App) {
    if prefs(cx).terms_accepted() {
        Command::CloseMain.send(cx);
    } else {
        Command::QuitNow.send(cx);
    }
}

fn button(spec: Spec, cx: &App) -> impl IntoElement {
    let p = Palette::current(cx);
    let is_close = spec.id == "win-close";
    let button = h_flex()
        .id(spec.id)
        .role(Role::Button)
        .aria_label(tr(spec.label, cx))
        .w(px(44.))
        .h(px(36.))
        .justify_center()
        .text_color(p.text_2)
        .hover(move |s| {
            if is_close {
                s.bg(p.danger_fill.rest).text_color(p.danger_fill.label)
            } else {
                s.bg(p.fill_hover).text_color(p.text_1)
            }
        })
        .child(icon(spec.mark, 12., cx));
    // Windows acts on these areas itself
    if cfg!(target_os = "windows") {
        return button.window_control_area(spec.area);
    }
    let act = spec.act;
    button
        .on_mouse_down(gpui_kit::MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            act(window, cx);
        })
}

pub fn window_buttons(window: &Window, cx: &App) -> impl IntoElement {
    let (label, mark) = if window.is_maximized() {
        ("window.restore", IconName::Minimize2)
    } else {
        ("window.maximize", IconName::Maximize2)
    };
    let specs = [
        Spec {
            id: "win-min",
            label: "window.minimize",
            mark: IconName::Minus,
            area: WindowControlArea::Min,
            act: |window, _| window.minimize_window(),
        },
        Spec {
            id: "win-max",
            label,
            mark,
            area: WindowControlArea::Max,
            act: |window, _| window.zoom_window(),
        },
        Spec {
            id: "win-close",
            label: "window.close",
            mark: IconName::X,
            area: WindowControlArea::Close,
            act: close,
        },
    ];
    h_flex()
        .flex_row_dir(cx)
        .absolute()
        .top_0()
        .inset_e(px(0.), cx)
        .occlude()
        .children(specs.map(|spec| button(spec, cx)))
}
