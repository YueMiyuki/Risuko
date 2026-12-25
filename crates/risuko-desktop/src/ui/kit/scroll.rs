use gpui_kit::component::v_flex;
use gpui_kit::{
    canvas, div, fill, px, AnyElement, App, Canvas, Div, ElementId, InteractiveElement as _,
    IntoElement, ParentElement, RenderOnce, ScrollHandle, Stateful,
    StatefulInteractiveElement as _, StyleRefinement, Styled, TestSupportExt as _, Window,
};

use crate::ui::spacing::inset;
use crate::ui::theme::Palette;

// A line shown while something goes on behind the edge. Whether it does is known once the
// content is laid out
fn edge(handle: &ScrollHandle, is_past: fn(&ScrollHandle) -> bool, cx: &App) -> Canvas<()> {
    let (handle, color) = (handle.clone(), Palette::current(cx).border);
    let line = canvas(
        |_, _, _| {},
        move |area, (), window, _| {
            if is_past(&handle) {
                window.paint_quad(fill(area, color));
            }
        },
    );
    line.absolute().left_0().right_0().h(px(1.))
}

pub fn scroll_edge(handle: &ScrollHandle, cx: &App) -> impl IntoElement {
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .child(edge(handle, |handle| handle.offset().y < px(0.), cx).top_0())
}

// The part of a dialog that scrolls, with room for the focus rings at its edges
pub fn scrolling(id: impl Into<ElementId>) -> Scroll {
    let id = id.into();
    let body = v_flex().id(id.clone()).min_h_0().p(inset::CHIP);
    Scroll { id, body }
}

#[derive(IntoElement)]
pub struct Scroll {
    id: ElementId,
    body: Stateful<Div>,
}

impl Styled for Scroll {
    fn style(&mut self) -> &mut StyleRefinement {
        self.body.style()
    }
}

impl ParentElement for Scroll {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.body.extend(elements);
    }
}

impl RenderOnce for Scroll {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = ElementId::from((self.id, "scroll"));
        let handle = window.use_keyed_state(key, cx, |_, _| ScrollHandle::new());
        let handle = handle.read(cx).clone();
        let is_cut = |handle: &ScrollHandle| handle.offset().y > -handle.max_offset().y;
        let body = self.body.overflow_y_scroll().track_scroll(&handle);
        v_flex()
            .relative()
            .min_h_0()
            .m(-inset::CHIP)
            .child(body.test_support())
            .child(scroll_edge(&handle, cx))
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .child(edge(&handle, is_cut, cx)),
            )
    }
}
