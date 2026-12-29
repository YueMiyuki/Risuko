use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, relative, transparent_black, App, ClickEvent, ElementId, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Toggled, Window,
};

use crate::ui::kit::KeyPress as _;
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::theme::{sp, Palette};

// A tiny window painted with the colors of one palette
// A rounded frame does not clip what is in it, so the picture is rounded itself
const PICTURE: Pixels = px(3.);

pub fn window_of(p: &Palette, width: f32, height: f32, cx: &App) -> impl IntoElement {
    let line = |share: f32, color| div().h(px(3.)).w(relative(share)).rounded(px(2.)).bg(color);
    let side = v_flex()
        .w(relative(0.28))
        .h_full()
        .p(inset::CHIP)
        .gap(gap::BOUND)
        .rounded_s(PICTURE, cx)
        .bg(p.surface_2)
        .child(line(1., p.text_3))
        .child(line(0.7, p.text_3));
    let main = v_flex()
        .flex_1()
        .min_w_0()
        .p(inset::CHIP)
        .gap(gap::BOUND)
        .child(line(0.8, p.text_1))
        .child(line(0.55, p.text_3))
        .child(line(0.65, p.primary));
    h_flex()
        .flex_row_dir(cx)
        .w(px(width))
        .h(px(height))
        .items_start()
        .rounded(PICTURE)
        .bg(p.bg)
        .child(side)
        .child(main)
}

// One choice: a picture with its name below
pub fn tile(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    is_on: bool,
    width: f32,
    picture: impl IntoElement,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let p = Palette::current(cx);
    let label: SharedString = label.into();
    let frame = div()
        .p(px(2.))
        .rounded(radius::CONTROL)
        .border_2()
        .border_color(if is_on {
            p.primary
        } else {
            transparent_black()
        })
        .child(
            div()
                .rounded(radius::inside(radius::CONTROL, px(4.)))
                .border_1()
                .border_color(p.border_strong)
                .child(picture),
        );
    v_flex()
        .id(id)
        // With the lines around the picture
        .w(px(width + 10.))
        .items_center()
        .gap(gap::BOUND)
        .rounded(radius::CONTROL)
        .cursor_pointer()
        .role(Role::RadioButton)
        .aria_label(label.clone())
        .aria_toggled(if is_on { Toggled::True } else { Toggled::False })
        .hover(move |s| s.bg(p.fill))
        .key_press(&p)
        .on_click(on_click)
        .child(frame)
        .child(
            div()
                .w_full()
                .text_center()
                .text_size(sp(11.))
                .text_color(if is_on { p.text_1 } else { p.text_2 })
                .when(is_on, |el| el.font_medium())
                .child(paragraph(label)),
        )
        .test_support()
}
