use gpui_kit::assets::IconName;
use gpui_kit::component::v_flex;
use gpui_kit::{App, Div, IntoElement, ParentElement as _, SharedString, Styled as _};

use super::button::Btn;
use super::icon::icon;
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, Palette};

pub fn empty(
    mark: IconName,
    text: impl Into<SharedString>,
    action: Option<Btn>,
    cx: &App,
) -> Div {
    let p = Palette::current(cx);
    v_flex()
        .flex_1()
        .size_full()
        .p(inset::EMPTY)
        .items_center()
        .justify_center()
        .gap(gap::GROUP)
        .child(icon(mark, 28., cx).text_color(p.text_3))
        .child(
            gpui_kit::div()
                .text_size(sp(13.))
                .text_color(p.text_3)
                .child(paragraph(text)),
        )
        .children(action.map(IntoElement::into_any_element))
}
