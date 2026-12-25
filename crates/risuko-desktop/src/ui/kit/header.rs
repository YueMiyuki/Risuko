use gpui_kit::base::{LayoutDirection, LogicalStyledExt as _};
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, App, InteractiveElement as _, IntoElement, ParentElement, Pixels,
    RenderOnce, SharedString, Styled as _, TestSupportExt as _, Window,
};

use super::drag::drag_area;
use super::text::TextStyle as _;
use crate::ui::spacing::{gap, page_inset};
use crate::ui::theme::Palette;

pub const HEADER_HEIGHT: Pixels = px(52.);

// The end padding of the top row, with room for the window buttons
pub fn top_row_end(window: &Window, cx: &App) -> Pixels {
    let side = page_inset(window);
    if cfg!(not(target_os = "macos")) {
        side + px(132.)
    } else if LayoutDirection::global(cx).is_rtl() {
        // macOS keeps its buttons on the left, where the row ends
        side.max(px(84.))
    } else {
        side
    }
}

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
        let title = drag_area("page-drag", window, cx);
        h_flex()
            .id("page-header")
            .flex_row_dir(cx)
            .w_full()
            .h(HEADER_HEIGHT)
            .flex_shrink_0()
            .ps(page_inset(window), cx)
            .pe(top_row_end(window, cx), cx)
            .gap(gap::PEER)
            .child(
                title
                    .flex()
                    .flex_row_dir(cx)
                    .flex_1()
                    .min_w_0()
                    .h_full()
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
