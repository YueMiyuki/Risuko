use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, ClickEvent, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};

use super::{icon, KeyPress as _, OnClick, TextStyle as _, TIP_DELAY};
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::theme::{sp, Palette};

#[derive(IntoElement)]
pub struct NavItem {
    id: SharedString,
    label: SharedString,
    mark: IconName,
    count: usize,
    is_on: bool,
    is_rail: bool,
    accent_fill: bool,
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
            accent_fill: false,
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

    pub fn accent_fill(mut self, accent_fill: bool) -> Self {
        self.accent_fill = accent_fill;
        self
    }
}

impl RenderOnce for NavItem {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = Palette::current(cx);
        let tip = self.label.clone();
        let active_bg = if self.accent_fill {
            p.primary_soft
        } else {
            p.fill_hover
        };
        h_flex()
            .id(self.id)
            .flex_row_dir(cx)
            .role(Role::Button)
            .aria_label(self.label.clone())
            .aria_selected(self.is_on)
            .h(px(28.))
            .rounded(radius::CONTROL)
            .gap(gap::PEER)
            .text_size(sp(13.))
            .text_color(if self.is_on { p.text_1 } else { p.text_2 })
            .key_press(&p)
            .on_click(self.on_click)
            .when(self.is_on, |el| el.bg(active_bg).font_medium())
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
