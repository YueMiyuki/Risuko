mod checks;
mod checks_view;
mod lines;
mod logs;
mod logs_view;
mod report;
mod source;
#[cfg(test)]
mod tests;

use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, AppContext as _, Axis, Context, Entity, Focusable as _, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, Window,
};

use checks::Checks;
use logs::Logs;

use crate::ui::frame::Page;
use crate::ui::kit::motion::page_slot;
use crate::ui::kit::{Header, Tabs};
use crate::ui::shared::tr;
use crate::ui::spacing::{gap, inset, page_inset};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
            self.logs.update(cx, |logs, _| logs.stop());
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
        self.logs.update(cx, |logs, _| logs.stop());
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
        let tabs = self.tabs(cx);
        let beside = match self.tab {
            Tab::Checks => self.checks.read(cx).summary(cx).into_any_element(),
            Tab::Logs => {
                let filters = self.logs.update(cx, |logs, cx| logs.filters(cx));
                filters.into_any_element()
            }
        };
        v_flex()
            .size_full()
            .child(header)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .flex_shrink_0()
                    .flex_wrap()
                    .items_start()
                    .justify_between()
                    .gap(gap::GROUP)
                    .px(page_inset(window))
                    .pb(inset::WELL)
                    .child(div().flex_shrink_0().child(tabs))
                    .child(beside),
            )
            .child(
                page_slot(
                    "health-slot",
                    self.tab as usize,
                    Axis::Horizontal,
                    window,
                    cx,
                )
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .map(|body| match self.tab {
                    Tab::Checks => body.child(self.checks.clone()),
                    Tab::Logs => body.child(self.logs.clone()),
                }),
            )
    }
}
