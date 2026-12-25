use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, App, InteractiveElement as _, IntoElement, ParentElement, Pixels,
    RenderOnce, SharedString, Styled as _, TestSupportExt as _, Window, WindowControlArea,
};

use super::text::TextStyle as _;
use crate::ui::spacing::{gap, page_inset};
use crate::ui::theme::Palette;

pub const HEADER_HEIGHT: Pixels = px(52.);
// Room for the window buttons, which macOS puts above the sidebar
pub const WINDOW_BUTTONS: f32 = if cfg!(target_os = "macos") { 0. } else { 132. };

#[derive(IntoElement)]
pub struct Header {
    title: SharedString,
    caption: Option<SharedString>,
    actions: Vec<AnyElement>,
}

impl Header {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            caption: None,
            actions: Vec::new(),
        }
    }

    pub fn caption(mut self, caption: Option<impl Into<SharedString>>) -> Self {
        self.caption = caption.map(Into::into);
        self
    }
}

impl ParentElement for Header {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.actions.extend(elements);
    }
}

impl RenderOnce for Header {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = Palette::current(cx);
        let side = page_inset(window);
        h_flex()
            .id("page-header")
            .flex_row_dir(cx)
            .window_control_area(WindowControlArea::Drag)
            .w_full()
            .h(HEADER_HEIGHT)
            .flex_shrink_0()
            .ps(side, cx)
            .pe(side + px(WINDOW_BUTTONS), cx)
            .gap(gap::PEER)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .flex_1()
                    .min_w_0()
                    .items_end()
                    .gap(gap::PEER)
                    .child(
                        div()
                            .id("page-title")
                            .flex_shrink_0()
                            .title(&p)
                            .child(self.title)
                            .test_support(),
                    )
                    .when_some(self.caption, |el, caption| {
                        el.child(
                            div()
                                .min_w_0()
                                .pb(px(4.))
                                .truncate()
                                .note(&p)
                                .child(caption),
                        )
                    }),
            )
            .children(self.actions)
    }
}
