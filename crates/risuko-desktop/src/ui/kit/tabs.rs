use std::rc::Rc;

use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, Div, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    RenderOnce, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};

use super::button::KeyPress as _;
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::theme::{sp, Palette};

type OnSelect<T> = Rc<dyn Fn(T, &mut Window, &mut App)>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    Words,
    Segments,
}

#[derive(IntoElement)]
pub struct Tabs<T: Copy + PartialEq + 'static> {
    items: Vec<(ElementId, SharedString, T)>,
    selected: T,
    look: Look,
    on_select: OnSelect<T>,
}

impl<T: Copy + PartialEq + 'static> Tabs<T> {
    pub fn new(selected: T, on_select: impl Fn(T, &mut Window, &mut App) + 'static) -> Self {
        Self {
            items: Vec::new(),
            selected,
            look: Look::Words,
            on_select: Rc::new(on_select),
        }
    }

    pub fn segments(mut self) -> Self {
        self.look = Look::Segments;
        self
    }

    pub fn tab(
        mut self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        value: T,
    ) -> Self {
        self.items.push((id.into(), label.into(), value));
        self
    }
}

fn underline(p: &Palette) -> Div {
    let line = div().absolute().bottom_0().h(px(2.));
    line.left(inset::CHIP)
        .right(inset::CHIP)
        .rounded_full()
        .bg(p.primary)
}

impl<T: Copy + PartialEq + 'static> RenderOnce for Tabs<T> {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = Palette::current(cx);
        let segments = self.look == Look::Segments;
        let tabs = self.items.into_iter().map(|(id, label, value)| {
            let on = value == self.selected;
            let select = self.on_select.clone();
            h_flex()
                .id(id)
                .role(Role::Tab)
                .aria_label(label.clone())
                .aria_selected(on)
                .relative()
                .h(px(if segments { 26. } else { 28. }))
                .rounded(radius::INNER)
                .justify_center()
                .key_press(&p)
                .cursor_pointer()
                .text_size(sp(13.))
                .font_medium()
                .whitespace_nowrap()
                .text_color(if on { p.text_1 } else { p.text_3 })
                .map(|el| {
                    if segments {
                        el.flex_1().px(inset::CONTROL)
                    } else {
                        el.px(inset::CHIP)
                    }
                })
                .when(on && segments, |el| el.bg(p.thumb).shadow(p.shadow_1()))
                .when(on && !segments, |el| {
                    el.font_semibold().child(underline(&p))
                })
                .hover(move |s| if on { s } else { s.text_color(p.text_2) })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    select(value, window, cx);
                })
                .child(label)
                .test_support()
        });
        h_flex()
            .id("tabs")
            .flex_row_dir(cx)
            .role(Role::TabList)
            .map(|el| {
                if segments {
                    el.p(px(2.)).gap(px(2.)).rounded(radius::CONTROL).bg(p.fill)
                } else {
                    el.gap(gap::PEER).mx(-inset::CHIP)
                }
            })
            .children(tabs)
    }
}
