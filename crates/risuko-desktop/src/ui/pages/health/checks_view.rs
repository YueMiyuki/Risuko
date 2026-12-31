use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, App, Context, Div, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use risuko_core::health::{HealthCheck, HealthStatus};

use super::checks::{Checks, Section};
use super::report::{rank, status_label, Fix, Run};
use crate::ui::kit::{
    fold_mark, icon, problem, scroll_edge, Btn, Group, KeyPress as _, TextStyle as _,
};
use crate::ui::paragraph::paragraph;
use crate::ui::shared::{i18n, tr};
use crate::ui::spacing::{gap, inset, page_inset, radius};
use crate::ui::theme::{sp, Palette};

// Check rows start under the name of their group
const INDENT: f32 = 22.;

fn mark(status: HealthStatus, side: f32, cx: &App) -> gpui_kit::component::Icon {
    let p = Palette::current(cx);
    let (name, color): (IconName, Hsla) = match status {
        HealthStatus::Ok => (IconName::CircleCheck, p.success),
        HealthStatus::Warn => (IconName::TriangleAlert, p.warning),
        HealthStatus::Fail => (IconName::CircleX, p.danger),
        HealthStatus::Skipped => (IconName::CircleDashed, p.text_3),
    };
    icon(name, side, cx).text_color(color)
}

impl Checks {
    pub fn summary(&self, cx: &App) -> Div {
        let p = Palette::current(cx);
        let problems = [HealthStatus::Fail, HealthStatus::Warn].into_iter();
        let problems = problems.filter_map(|status| {
            let count = self.count(status);
            (count > 0).then(|| {
                h_flex()
                    .flex_row_dir(cx)
                    .gap(gap::BOUND)
                    .child(mark(status, 14., cx))
                    .child(tr(status_label(status), cx))
                    .child(div().note(&p).child(count.to_string()))
            })
        });
        h_flex()
            .flex_row_dir(cx)
            .h(px(30.))
            .gap(gap::GROUP)
            .body(&p)
            .children(problems)
    }

    fn head(&self, index: usize, section: &Section, cx: &mut Context<Self>) -> AnyElement {
        let p = Palette::current(cx);
        let id = section.group.id();
        let name = tr(&format!("health.categories.{id}"), cx);
        let is_open = section.is_open == Some(true);
        let counts = [
            HealthStatus::Fail,
            HealthStatus::Warn,
            HealthStatus::Skipped,
            HealthStatus::Ok,
        ]
        .into_iter()
        .filter_map(|status| {
            let count = section.answer.count(status);
            let label = tr(status_label(status), cx);
            (count > 0).then(|| {
                h_flex()
                    .id(SharedString::from(format!("health-count-{id}-{status:?}")))
                    .aria_label(format!("{label} {count}"))
                    .flex_row_dir(cx)
                    .gap(gap::BOUND)
                    .note(&p)
                    .child(mark(status, 12., cx))
                    .child(count.to_string())
                    .test_support()
            })
        })
        .collect::<Vec<_>>();
        let toggle = h_flex()
            .id(SharedString::from(format!("health-grp-{id}")))
            .role(Role::Button)
            .aria_label(name.clone())
            .aria_expanded(is_open)
            .flex_row_dir(cx)
            .flex_1()
            .min_w_0()
            .h(px(28.))
            .px(inset::CHIP)
            .mx(-inset::CHIP)
            .gap(gap::PEER)
            .rounded(radius::CONTROL)
            .cursor_pointer()
            .hover(move |s| s.bg(p.fill))
            .key_press(&p)
            .on_click(cx.listener(move |checks, _, _, cx| checks.toggle(index, cx)))
            .child(icon(fold_mark(is_open), 14., cx).text_color(p.text_3))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .body(&p)
                    .font_medium()
                    .child(name),
            )
            .child(div().flex_1())
            .child(h_flex().flex_row_dir(cx).gap(gap::GROUP).children(counts))
            .test_support();
        let run = Btn::icon(
            SharedString::from(format!("health-run-{id}")),
            IconName::RefreshCw,
            tr("health.run-group", cx),
        )
        .last()
        .busy(section.is_busy())
        .on_click(cx.listener(move |checks, _, window, cx| {
            checks.run(index, Run::Quick, window, cx);
        }));
        h_flex()
            .flex_row_dir(cx)
            .px(inset::WELL)
            .py(inset::CHIP)
            .gap(gap::PEER)
            .child(toggle)
            .child(run)
            .into_any_element()
    }

    fn line(&self, check: &HealthCheck, cx: &mut Context<Self>) -> AnyElement {
        let p = Palette::current(cx);
        let status = tr(status_label(check.status), cx);
        let fix = Fix::of(check).map(|fix| {
            let id = SharedString::from(format!("fix-{}", check.id));
            Btn::new(id, tr(fix.label(), cx))
                .small()
                .busy(fix == Fix::RestartEngine && self.is_restarting)
                .on_click(cx.listener(move |checks, _, window, cx| {
                    checks.apply(fix, window, cx);
                }))
        });
        h_flex()
            .id(SharedString::from(format!("health-check-{}", check.id)))
            .aria_label(format!("{status}: {}", check.message))
            .flex_row_dir(cx)
            .flex_wrap()
            .justify_flex_end()
            .ps(inset::WELL + px(INDENT), cx)
            .pe(inset::WELL, cx)
            .py(inset::CONTROL)
            .gap(gap::PEER)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .flex_1()
                    .min_w(px(220.))
                    .items_start()
                    .gap(gap::PEER)
                    .child(
                        h_flex()
                            .h(sp(18.))
                            .flex_shrink_0()
                            .child(mark(check.status, 14., cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .body(&p)
                            .line_height(sp(18.))
                            .child(paragraph(check.message.clone())),
                    ),
            )
            .children(fix)
            .test_support()
            .into_any_element()
    }
}

impl Render for Checks {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let error = self.error.as_ref().map(|error| {
            let text = i18n(cx).t_args("health.error", &[("error", error)]);
            problem(text, cx)
        });
        let mut rows = Vec::new();
        let mut sections: Vec<_> = self.sections.iter().enumerate().collect();
        sections.sort_by_key(|(_, section)| rank(section.answer.status()));
        for (index, section) in sections {
            rows.push(self.head(index, section, cx));
            if section.is_open == Some(true) {
                let checks = section.answer.checks.iter();
                rows.extend(checks.map(|check| self.line(check, cx)));
            }
        }
        let list = div()
            .id("health-view")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .px(page_inset(window))
            .child(
                v_flex()
                    .w_full()
                    .pb(inset::PAGE)
                    .gap(gap::GROUP)
                    .when_some(error, |el, error| el.child(error))
                    .child(Group::new().framed().children(rows)),
            )
            .test_support();
        div()
            .relative()
            .size_full()
            .child(list)
            .child(scroll_edge(&self.scroll, cx))
    }
}
