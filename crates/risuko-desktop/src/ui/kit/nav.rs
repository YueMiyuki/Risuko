use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, ClickEvent, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};

use super::{icon, keep_activation_key, OnClick, TextStyle as _, TIP_DELAY};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{focus_ring, sp, Palette};

#[derive(IntoElement)]
pub struct NavItem {
    id: SharedString,
    label: SharedString,
    mark: IconName,
    count: usize,
    is_on: bool,
    is_rail: bool,
    height: f32,
    on_click: OnClick,
}

impl NavItem {
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        mark: IconName,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            mark,
            count: 0,
            is_on: false,
            is_rail: false,
            height: 30.,
            on_click: Box::new(on_click),
        }
    }

    pub fn count(mut self, count: usize) -> Self {
        self.count = count;
        self
    }

    pub fn on(mut self, is_on: bool) -> Self {
        self.is_on = is_on;
        self
    }

    pub fn rail(mut self, is_rail: bool) -> Self {
        self.is_rail = is_rail;
        self
    }

    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }
}

impl RenderOnce for NavItem {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = Palette::current(cx);
        let tip = self.label.clone();
        h_flex()
            .id(self.id)
            .flex_row_dir(cx)
            .role(Role::Button)
            .aria_label(self.label.clone())
            .aria_selected(self.is_on)
            .h(px(self.height))
            .rounded(px(7.))
            .gap(gap::PEER)
            .text_size(sp(13.))
            .text_color(if self.is_on { p.text_1 } else { p.text_2 })
            .focusable()
            .tab_stop(true)
            .focus_visible(move |s| focus_ring(s, &p))
            .on_key_down(keep_activation_key)
            .on_click(self.on_click)
            .when(self.is_on, |el| el.bg(p.fill_hover).font_medium())
            // Always there: one that comes and goes stays hovered until the pointer moves
            .hover(move |s| {
                if self.is_on {
                    s
                } else {
                    s.bg(p.fill).text_color(p.text_1)
                }
            })
            .when(!self.is_on, |el| el.active(move |s| s.bg(p.fill_hover)))
            .child(icon(self.mark, 15., cx).when(self.is_on, |el| el.text_color(p.primary)))
            .map(|el| {
                if self.is_rail {
                    return el
                        .w(px(36.))
                        .justify_center()
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .tooltip_show_delay(TIP_DELAY);
                }
                el.w_full()
                    .px(inset::CONTROL)
                    .child(div().flex_1().min_w_0().truncate().child(self.label))
                    .when(self.count > 0, |el| {
                        el.child(div().note(&p).child(self.count.to_string()))
                    })
            })
            .test_support()
    }
}
