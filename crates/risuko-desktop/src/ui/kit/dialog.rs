use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, App, Div, ElementId, InteractiveElement as _, IntoElement, ParentElement,
    RenderOnce, Role, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};

use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, Palette};

// The part of a dialog that scrolls, with room for the focus rings at its edges
pub fn scrolling(id: impl Into<ElementId>) -> Stateful<Div> {
    v_flex()
        .id(id)
        .min_h_0()
        .overflow_y_scroll()
        .m(-inset::CHIP)
        .p(inset::CHIP)
}

#[derive(IntoElement)]
pub struct Sheet {
    id: ElementId,
    title: SharedString,
    width: f32,
    mark: Option<AnyElement>,
    text: Option<SharedString>,
    body: Vec<AnyElement>,
    start: Vec<AnyElement>,
    actions: Vec<AnyElement>,
}

impl Sheet {
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            width: 400.,
            mark: None,
            text: None,
            body: Vec::new(),
            start: Vec::new(),
            actions: Vec::new(),
        }
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    // A picture above the title, with both centred
    pub fn mark(mut self, mark: impl IntoElement) -> Self {
        self.mark = Some(mark.into_any_element());
        self
    }

    pub fn text(mut self, text: impl Into<SharedString>) -> Self {
        self.text = Some(text.into());
        self
    }

    pub fn start(mut self, el: impl IntoElement) -> Self {
        self.start.push(el.into_any_element());
        self
    }

    pub fn action(mut self, el: impl IntoElement) -> Self {
        self.actions.push(el.into_any_element());
        self
    }
}

impl ParentElement for Sheet {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.body.extend(elements);
    }
}

impl RenderOnce for Sheet {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = Palette::current(cx);
        let is_centred = self.mark.is_some();
        v_flex()
            .id(self.id)
            .role(Role::Dialog)
            .aria_label(self.title.clone())
            .w(px(self.width))
            .max_w_full()
            .max_h_full()
            .min_h_0()
            .p(inset::DIALOG)
            .gap(gap::SECTION)
            .rounded(px(14.))
            .bg(p.popover)
            .border_1()
            .border_color(p.border)
            .shadow(p.shadow_3())
            .child(
                v_flex()
                    .gap(gap::PEER)
                    .when(is_centred, |el| el.items_center().text_center())
                    .children(self.mark)
                    .child(
                        div()
                            .text_size(sp(15.))
                            .font_semibold()
                            .text_color(p.text_1)
                            .child(self.title),
                    )
                    .when_some(self.text, |el, text| {
                        el.child(
                            div()
                                .text_size(sp(13.))
                                .text_color(p.text_2)
                                .child(paragraph(text)),
                        )
                    }),
            )
            .children(self.body)
            .when(!self.actions.is_empty() || !self.start.is_empty(), |el| {
                el.child(
                    h_flex()
                        .flex_row_dir(cx)
                        .justify_between()
                        .when(is_centred, |el| el.justify_center())
                        .gap(gap::PEER)
                        .when(!is_centred, |el| {
                            el.child(h_flex().flex_row_dir(cx).children(self.start))
                        })
                        .child(
                            h_flex()
                                .flex_row_dir(cx)
                                .gap(gap::PEER)
                                .children(self.actions),
                        ),
                )
            })
            .on_click(|_, _, cx| cx.stop_propagation())
            .test_support()
    }
}
