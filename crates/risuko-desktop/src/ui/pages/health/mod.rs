mod checks;
mod checks_view;
mod lines;
mod logs;
mod logs_view;
mod report;
mod source;
#[cfg(test)]
mod tests;

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::base::{ElementExt as _, LogicalStyledExt as _};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, px, AppContext as _, Axis, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, Styled as _, Subscription,
    TestSupportExt as _, Window,
};

use checks::Checks;
use logs::Logs;

use crate::ui::frame::Page;
use crate::ui::kit::motion::page_slot;
use crate::ui::kit::{Header, Tabs};
use crate::ui::shared::tr;
use crate::ui::spacing::{gap, inset, page_inset};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd)]
enum Tab {
    Checks,
    Logs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Visibility {
    Shown,
    Hidden,
}

pub struct HealthPage {
    tab: Tab,
    visibility: Visibility,
    checks: Entity<Checks>,
    logs: Entity<Logs>,
    toolbar_width: Rc<Cell<Pixels>>,
    tabs_width: Rc<Cell<Pixels>>,
    _watched: [Subscription; 2],
}

impl HealthPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let checks = cx.new(|cx| Checks::new(window, cx));
        let logs = cx.new(|cx| Logs::new(window, cx));
        let watched = [
            cx.observe(&checks, |_, _, cx| cx.notify()),
            cx.observe(&logs, |_, _, cx| cx.notify()),
        ];
        Self {
            tab: Tab::Checks,
            visibility: Visibility::Hidden,
            checks,
            logs,
            toolbar_width: Rc::default(),
            tabs_width: Rc::default(),
            _watched: watched,
        }
    }

    // Only the tab on screen reads anything
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_shown = self.visibility == Visibility::Shown;
        if is_shown && self.tab == Tab::Checks {
            self.checks
                .update(cx, |checks, cx| checks.start(window, cx));
        } else {
            self.checks.update(cx, |checks, _| checks.stop());
        }
        if is_shown && self.tab == Tab::Logs {
            self.logs.update(cx, |logs, cx| logs.start(window, cx));
        } else {
            self.logs.update(cx, Logs::stop);
        }
    }

    fn pick(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = tab;
        self.follow(window, cx);
        cx.notify();
    }

    fn tabs(&self, cx: &mut Context<Self>) -> Tabs<Tab> {
        let page = cx.weak_entity();
        Tabs::new(self.tab, move |tab, window, cx| {
            let _ = page.update(cx, |page, cx| page.pick(tab, window, cx));
        })
        .segments()
        .tab("health-tab-checks", tr("health.checks", cx), Tab::Checks)
        .tab(
            "health-tab-logs",
            tr("health.categories.logs", cx),
            Tab::Logs,
        )
    }
}

impl Page for HealthPage {
    fn shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.visibility = Visibility::Shown;
        self.follow(window, cx);
    }

    fn hidden(&mut self, cx: &mut Context<Self>) {
        self.visibility = Visibility::Hidden;
        self.checks.update(cx, |checks, _| checks.stop());
        self.logs.update(cx, Logs::stop);
    }

    fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pick(Tab::Logs, window, cx);
        let query = self.logs.read(cx).query.clone();
        query.focus_handle(cx).focus(window, cx);
    }
}

impl Render for HealthPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = Header::new(tr("app.nav-health", cx));
        let header = match self.tab {
            Tab::Checks => {
                let checks = self.checks.clone();
                let actions = checks.update(cx, |checks, cx| checks.actions(cx));
                header
                    .caption(checks.read(cx).caption(cx))
                    .children(actions)
            }
            Tab::Logs => {
                let logs = self.logs.clone();
                header.children(logs.update(cx, |logs, cx| logs.actions(cx)))
            }
        };
        let side = page_inset(window);
        let seen_bar = self.toolbar_width.clone();
        let seen_tabs = self.tabs_width.clone();
        let tabs_box = div()
            .flex_shrink_0()
            .on_prepaint(move |bounds, window, _| {
                if seen_tabs.replace(bounds.size.width) != bounds.size.width {
                    window.refresh();
                }
            })
            .child(self.tabs(cx));
        let toolbar = match self.tab {
            Tab::Checks => h_flex()
                .flex_row_dir(cx)
                .flex_wrap()
                .w_full()
                .items_center()
                .justify_between()
                .gap_x(gap::REGION)
                .gap_y(gap::GROUP)
                .child(tabs_box)
                .child(self.checks.read(cx).summary(cx))
                .into_any_element(),
            Tab::Logs => {
                let avail = self.toolbar_width.get();
                let avail = if avail > px(0.) {
                    avail
                } else {
                    (window.viewport_size().width - side * 2.).max(px(0.))
                };
                let tabs_w = self.tabs_width.get().max(px(96.));
                let bar = self
                    .logs
                    .update(cx, |logs, cx| logs.filters(avail, tabs_w, window, cx));
                if bar.inline {
                    h_flex()
                        .flex_row_dir(cx)
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(gap::REGION)
                        .child(tabs_box)
                        .child(bar.element)
                        .into_any_element()
                } else {
                    v_flex()
                        .w_full()
                        .items_start()
                        .gap(gap::GROUP)
                        .child(tabs_box)
                        .child(bar.element)
                        .into_any_element()
                }
            }
        };
        let (tab, slot) = page_slot("health-slot", self.tab, Axis::Horizontal, window, cx);
        let slot = slot.flex().flex_col().flex_1().min_h_0();
        v_flex()
            .size_full()
            .child(header)
            .child(
                div()
                    .id("health-toolbar")
                    .flex_shrink_0()
                    .w_full()
                    .px(side)
                    .py(inset::WELL)
                    .on_prepaint(move |bounds, window, _| {
                        let inner = (bounds.size.width - side * 2.).max(px(0.));
                        if seen_bar.replace(inner) != inner {
                            window.refresh();
                        }
                    })
                    .child(toolbar)
                    .test_support(),
            )
            .child(match tab {
                Tab::Checks => slot.child(self.checks.clone()),
                Tab::Logs => slot.child(self.logs.clone()),
            })
    }
}
