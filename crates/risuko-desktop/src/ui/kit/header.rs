use gpui_kit::base::{LayoutDirection, LogicalStyledExt as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, App, InteractiveElement as _, IntoElement, ParentElement, Pixels,
    RenderOnce, SharedString, Styled as _, TestSupportExt as _, Window,
};

use super::drag::drag_area;
use super::text::TextStyle as _;
use crate::ui::shared::prefs;
use crate::ui::spacing::{gap, page_inset};
use crate::ui::theme::{sp, Palette};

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

    pub fn search(self, width: f32, field: Input) -> Self {
        let field = div().w(px(width)).min_w(px(88.)).child(field);
        // It gives way before the title does
        self.child(field.flex_shrink(100.))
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
        let bordered = prefs(cx).ui_layout().chrome_borders;
        let side = page_inset(window);
        let line = sp(32.);
        let title = drag_area("page-drag", window, cx);
        let bar = h_flex()
            .id("page-header")
            .flex_row_dir(cx)
            .w_full()
            .h(HEADER_HEIGHT)
            .flex_shrink_0()
            .ps(side, cx)
            .pe(top_row_end(window, cx), cx)
            .gap(gap::PEER)
            .child(
                title
                    .flex()
                    .flex_auto()
                    .min_w_0()
                    .h_full()
                    .items_center()
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .items_end()
                            .w_full()
                            .h(line)
                            .gap(gap::PEER)
                            .child(
                                div()
                                    .id("page-title")
                                    .min_w_0()
                                    .truncate()
                                    .title(&p)
                                    .child(self.title)
                                    .test_support(),
                            )
                            .children(self.caption.map(|caption| {
                                // Asks for no room, and without room it wraps out of sight
                                h_flex()
                                    .flex_row_dir(cx)
                                    .flex_wrap()
                                    .items_end()
                                    .w(px(0.))
                                    .flex_grow(1.)
                                    .h(line)
                                    .overflow_hidden()
                                    .child(div().h_full())
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .pb(gap::BOUND)
                                            .whitespace_nowrap()
                                            .note(&p)
                                            .child(caption),
                                    )
                            })),
                    ),
            )
            .children(self.actions);
        v_flex()
            .w_full()
            .flex_shrink_0()
            .child(bar)
            .when(bordered, |el| {
                el.child(div().mx(side).h(px(1.)).bg(p.border))
            })
    }
}
