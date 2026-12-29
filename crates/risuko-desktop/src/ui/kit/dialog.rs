use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, App, Div, ElementId, InteractiveElement as _, IntoElement, ParentElement,
    RenderOnce, Role, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};

use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::theme::{sp, Palette};

// What every dialog lies on, bare for one that arranges its own content
pub fn dialog_card(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    width: f32,
    cx: &App,
) -> Stateful<Div> {
    let p = Palette::current(cx);
    v_flex()
        .id(id)
        .role(Role::Dialog)
        .aria_label(title)
        .w(px(width))
        .max_w_full()
        .max_h_full()
        .min_h_0()
        .rounded(radius::DIALOG)
        .bg(p.popover)
        .border_1()
        .border_color(p.border)
        .shadow(p.shadow_3())
        .on_click(|_, _, cx| cx.stop_propagation())
}

#[derive(IntoElement)]
pub struct Sheet {
    id: ElementId,
    title: SharedString,
    width: f32,
    slot: Div,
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
            slot: div(),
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

    // Holds the pages of a dialog that has several
    pub fn slot(mut self, slot: Div) -> Self {
        self.slot = slot;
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
        let content = self
            .slot
            .flex()
            .flex_col()
            .min_h_0()
            .p(inset::DIALOG)
            .gap(gap::SECTION)
            .child(
                v_flex()
                    .gap(gap::PEER)
                    .child(
                        div()
                            .text_size(sp(15.))
                            .font_semibold()
                            .text_color(p.text_1)
                            .child(self.title.clone()),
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
                        .flex_wrap()
                        .gap(gap::PEER)
                        .child(h_flex().flex_row_dir(cx).children(self.start))
                        .child(
                            h_flex()
                                .flex_row_dir(cx)
                                .flex_grow(1.)
                                .justify_flex_end()
                                .gap(gap::PEER)
                                .children(self.actions),
                        ),
                )
            });
        dialog_card(self.id, self.title, self.width, cx)
            .overflow_hidden()
            .child(content)
            .test_support()
    }
}
