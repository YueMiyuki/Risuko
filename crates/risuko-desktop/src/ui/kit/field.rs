use gpui_kit::assets::IconName;
use gpui_kit::base::LayoutDirection;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{AnyInputState, Input, InputState, Textarea, TextareaState};
use gpui_kit::component::select::{Select, SelectDelegate, SelectItem, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{v_flex, Sizable as _, StyledExt as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, Div, ElementId, Entity, Hsla, IntoElement, ParentElement as _, SharedString,
    Styled, Window,
};

use super::icon::icon;
use crate::ui::paragraph::{is_right_to_left, paragraph};
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::theme::{mono_font_family, sp, Palette};

const FIELD_HEIGHT: f32 = 30.;

#[derive(Clone)]
pub struct Choice<T>(pub String, pub T);

impl<T: Clone + PartialEq> SelectItem for Choice<T> {
    type Value = T;

    fn title(&self) -> SharedString {
        self.0.clone().into()
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div().text_size(sp(13.)).child(self.0.clone())
    }

    fn value(&self) -> &T {
        &self.1
    }
}

// The start of a path or link is what must stay in view, also in a right-to-left interface
fn starts_on_the_left(state: &Entity<InputState>, cx: &App) -> bool {
    if !LayoutDirection::global(cx).is_rtl() {
        return true;
    }
    let value = state.read(cx).value();
    let letter = value.chars().find(|c| c.is_alphabetic());
    letter.is_some_and(|c| !is_right_to_left(c))
}

// White like paper in a light window, lifted off the ground in a dark one
pub(super) fn field_color(p: &Palette) -> Hsla {
    if p.is_dark {
        p.fill
    } else {
        p.bg
    }
}

pub fn text_field(state: &Entity<InputState>, cx: &App) -> Input {
    let p = Palette::current(cx);
    Styled::h(Input::new(state), px(FIELD_HEIGHT))
        .when(starts_on_the_left(state, cx), |input| input.text_left())
        .min_w_0()
        .px(inset::CONTROL)
        .py_0()
        .rounded(radius::CONTROL)
        .bg(field_color(&p))
        .border_color(p.border)
        .text_size(sp(13.))
}

pub fn search_field(state: &Entity<InputState>, cx: &App) -> Input {
    let p = Palette::current(cx);
    text_field(state, cx)
        .bg(p.fill)
        .border_color(gpui_kit::transparent_black())
        .prefix(icon(IconName::Search, 13., cx).text_color(p.text_3))
        .cleanable(true)
}

pub fn text_area(state: &Entity<TextareaState>, cx: &App) -> Textarea {
    let p = Palette::current(cx);
    // The library pads the text itself, in this size by as much as a field of one line
    Textarea::new(state)
        .small()
        .min_w_0()
        .min_h(px(64.))
        .py(inset::CHIP)
        .rounded(radius::CONTROL)
        .bg(field_color(&p))
        .border_color(p.border)
        .text_size(sp(13.))
}

// The wide spaces of a monospaced font tear an Arabic hint apart
pub fn code_area(state: &Entity<TextareaState>, cx: &App) -> Textarea {
    let arabic_hint = LayoutDirection::global(cx).is_rtl() && state.read(cx).value().is_empty();
    text_area(state, cx)
        .text_size(sp(12.))
        .when(!arabic_hint, |field| field.font_family(mono_font_family()))
}

pub fn picker<D>(state: &Entity<SelectState<D>>, cx: &App) -> Select<D>
where
    D: SelectDelegate + 'static,
    <D::Item as SelectItem>::Value: PartialEq + Clone,
{
    let p = Palette::current(cx);
    Select::new(state)
        .w_full()
        .h(px(FIELD_HEIGHT))
        .px(inset::CONTROL)
        .py_0()
        .bg(field_color(&p))
        .border_color(p.border)
        .text_size(sp(13.))
}

pub fn check(
    id: impl Into<ElementId>,
    checked: bool,
    label: impl Into<SharedString>,
    on_change: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> Checkbox {
    Checkbox::new(id)
        .checked(checked)
        .label(label.into())
        .on_click(move |on, window, cx| on_change(*on, window, cx))
}

pub fn switch(
    id: impl Into<ElementId>,
    on: bool,
    label: impl Into<SharedString>,
    on_change: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> Switch {
    Switch::new(id)
        .checked(on)
        .accessibility_label(label)
        .on_click(move |on, window, cx| on_change(*on, window, cx))
}

pub fn labelled(label: impl Into<SharedString>, control: impl IntoElement, cx: &App) -> Div {
    let p = Palette::current(cx);
    v_flex()
        .min_w_0()
        .gap(gap::BOUND)
        .child(
            div()
                .text_size(sp(12.))
                .font_medium()
                .text_color(p.text_2)
                .child(paragraph(label)),
        )
        .child(control)
}

pub fn problem(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(sp(12.))
        .text_color(Palette::current(cx).danger)
        .child(paragraph(text))
}

pub fn is_composing(window: &mut Window, cx: &mut App) -> bool {
    match window.focused_input(cx) {
        Some(AnyInputState::Input(state)) => state.read(cx).is_composing(),
        Some(AnyInputState::Textarea(state)) => state.read(cx).is_composing(),
        Some(AnyInputState::Editor(state)) => state.read(cx).is_composing(),
        Some(AnyInputState::Otp(_)) | None => false,
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, Empty, TestAppContext, WindowOptions};

    use super::*;

    #[gpui_kit::test]
    fn paths_start_on_the_left_in_a_right_to_left_interface(cx: &mut TestAppContext) {
        let (window, _) = cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| cx.new(|_| Empty))
                .expect("open window")
        });
        cx.update_window(window, |_, window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx));
            for (value, left) in [
                ("", false),
                ("16", false),
                ("مجلد (2)", false),
                ("/Users/x/مجلد", true),
                ("https://127.0.0.1", true),
            ] {
                input.update(cx, |input, cx| input.set_value(value, window, cx));
                LayoutDirection::set_global(LayoutDirection::Rtl, cx);
                assert_eq!(starts_on_the_left(&input, cx), left, "{value}");
                LayoutDirection::set_global(LayoutDirection::Ltr, cx);
                assert!(starts_on_the_left(&input, cx), "{value}");
            }
        })
        .expect("window");
    }
}
