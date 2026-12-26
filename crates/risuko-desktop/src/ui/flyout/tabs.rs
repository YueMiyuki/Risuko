use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    px, App, Context, InteractiveElement as _, IntoElement, ParentElement as _, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, UniformListScrollHandle,
};
use risuko_core::tasks::TaskFilter;

use super::Flyout;
use crate::ui::kit::{icon, keep_activation_key, TIP_DELAY};
use crate::ui::shared::tr;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{focus_ring, sp, Palette};

const TABS: [(TaskFilter, &str, &str, IconName); 5] = [
    (
        TaskFilter::All,
        "fly-tab-all",
        "task.all",
        IconName::LayoutList,
    ),
    (
        TaskFilter::Active,
        "fly-tab-act",
        "task.active",
        IconName::Download,
    ),
    (
        TaskFilter::Waiting,
        "fly-tab-wait",
        "task.waiting",
        IconName::Clock,
    ),
    (
        TaskFilter::Completed,
        "fly-tab-done",
        "task.completed",
        IconName::CircleCheck,
    ),
    (
        TaskFilter::Stopped,
        "fly-tab-stop",
        "task.stopped",
        IconName::CircleX,
    ),
];

fn place_in_row(filter: TaskFilter) -> usize {
    TABS.iter().position(|tab| tab.0 == filter).unwrap_or(0)
}

impl Flyout {
    pub(super) fn show_filter(&mut self, filter: TaskFilter, cx: &mut Context<Self>) {
        if self.feed.read(cx).query().view != filter {
            self.scroll = UniformListScrollHandle::new();
            self.ask(|query| query.view = filter, cx);
        }
    }

    // Follows the rows, which stay until those of the other tab are there
    pub(super) fn shown_tab(&self, cx: &App) -> usize {
        place_in_row(self.feed.read(cx).shown_filter())
    }

    pub(super) fn step_filter(&mut self, step: isize, cx: &mut Context<Self>) {
        let at = place_in_row(self.feed.read(cx).query().view);
        let next = (at as isize + step).rem_euclid(TABS.len() as isize);
        self.show_filter(TABS[next as usize].0, cx);
    }

    pub(super) fn tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let counts = &self.feed.read(cx).list().counts;
        let shown = self.feed.read(cx).query().view;
        let counts = [
            counts.all,
            counts.active,
            counts.waiting,
            counts.completed,
            counts.stopped,
        ];
        let tabs = TABS
            .into_iter()
            .zip(counts)
            .map(|((filter, id, label, mark), count)| {
                let label = SharedString::from(tr(label, cx));
                let tip = label.clone();
                let is_on = filter == shown;
                h_flex()
                    .id(id)
                    .role(Role::Tab)
                    .aria_label(label)
                    .aria_selected(is_on)
                    .flex_1()
                    .h(px(24.))
                    .justify_center()
                    .gap(gap::BOUND)
                    .rounded(px(6.))
                    .focusable()
                    .tab_stop(true)
                    .focus_visible(move |s| focus_ring(s, &p))
                    .on_key_down(keep_activation_key)
                    .text_size(sp(11.5))
                    .font_medium()
                    .text_color(if is_on { p.text_1 } else { p.text_3 })
                    .when(is_on, |el| el.bg(p.thumb).shadow(p.shadow_1()))
                    .hover(move |s| if is_on { s } else { s.text_color(p.text_1) })
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .tooltip_show_delay(TIP_DELAY)
                    .on_click(cx.listener(move |flyout, _, _, cx| flyout.show_filter(filter, cx)))
                    .child(icon(mark, 14., cx))
                    .children((count > 0).then(|| count.to_string()))
                    .test_support()
            });
        h_flex()
            .flex_row_dir(cx)
            .flex_shrink_0()
            .mx(inset::WELL)
            .p(px(2.))
            .gap(px(2.))
            .rounded(px(8.))
            .bg(p.fill)
            .children(tabs)
    }
}
