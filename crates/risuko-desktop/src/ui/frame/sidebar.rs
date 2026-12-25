use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    WindowControlArea,
};
use risuko_core::engine::counts::TaskCounts;
use risuko_core::tasks::TaskFilter;
use risuko_core::utils::format::format_speed_precision;
use risuko_core::utils::speed_limit::EngineMode;

use crate::shell::{Command, Place};
use crate::ui::kit::{icon, keep_activation_key, Btn, OnClick, TextStyle as _, HEADER_HEIGHT, TIP_DELAY};
use crate::ui::shared::{core, prefs, run_on_core, tr};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{focus_ring, sp, Palette};

const WIDTH: f32 = 208.;
// Wide enough for the window buttons of macOS
const RAIL: f32 = if cfg!(target_os = "macos") { 76. } else { 56. };

pub const FILTERS: [(TaskFilter, &str, &str, IconName); 6] = [
    (TaskFilter::All, "filter-all", "task.all", IconName::LayoutList),
    (TaskFilter::Active, "filter-active", "task.active", IconName::Download),
    (TaskFilter::Waiting, "filter-waiting", "task.waiting", IconName::Clock),
    (TaskFilter::Completed, "filter-complete", "task.completed", IconName::CircleCheck),
    (TaskFilter::Stopped, "filter-stopped", "task.stopped", IconName::CircleX),
    (TaskFilter::Scheduled, "filter-scheduled", "task.scheduled", IconName::CalendarClock),
];

fn count_of(filter: TaskFilter, counts: &TaskCounts) -> usize {
    match filter {
        TaskFilter::All => counts.all,
        TaskFilter::Active => counts.active,
        TaskFilter::Waiting => counts.waiting,
        TaskFilter::Completed => counts.completed,
        TaskFilter::Stopped => counts.stopped,
        TaskFilter::Scheduled => counts.scheduled,
    }
}

#[derive(IntoElement)]
struct Item {
    id: &'static str,
    label: SharedString,
    mark: IconName,
    count: usize,
    is_on: bool,
    is_rail: bool,
    on_click: OnClick,
}

impl RenderOnce for Item {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = Palette::current(cx);
        let tip = self.label.clone();
        h_flex()
            .id(self.id)
            .flex_row_dir(cx)
            .role(Role::Button)
            .aria_label(self.label.clone())
            .aria_selected(self.is_on)
            .h(px(30.))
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
            .when(!self.is_on, |el| {
                el.hover(move |s| s.bg(p.fill).text_color(p.text_1))
                    .active(move |s| s.bg(p.fill_hover))
            })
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

#[derive(IntoElement)]
pub struct Sidebar {
    pub place: Place,
    pub filter: TaskFilter,
    pub counts: TaskCounts,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub is_rail: bool,
    pub on_filter: Rc<dyn Fn(TaskFilter, &mut Window, &mut App)>,
}

impl Sidebar {
    fn filters(&self, is_rail: bool, cx: &App) -> Vec<Item> {
        FILTERS
            .into_iter()
            .map(|(filter, id, label, mark)| {
                let select = self.on_filter.clone();
                Item {
                    id,
                    label: tr(label, cx).into(),
                    mark,
                    count: count_of(filter, &self.counts),
                    is_on: self.place == Place::Tasks && self.filter == filter,
                    is_rail,
                    on_click: Box::new(move |_, window, cx| select(filter, window, cx)),
                }
            })
            .collect()
    }

    fn places(&self, is_rail: bool, cx: &App) -> [Item; 2] {
        [
            (Place::Share, "nav-share", "app.nav-share", IconName::Share2),
            (Place::Soulseek, "nav-soulseek", "app.nav-soulseek", IconName::Headphones),
        ]
        .map(|(place, id, label, mark)| Item {
            id,
            label: tr(label, cx).into(),
            mark,
            count: 0,
            is_on: self.place == place,
            is_rail,
            on_click: Box::new(move |_, _, cx| Command::Go(place).send(cx)),
        })
    }

    fn speeds(&self, is_rail: bool, cx: &App) -> impl IntoElement {
        let p = Palette::current(cx);
        let is_limited = prefs(cx).engine_mode() == EngineMode::Limit;
        let speed = |mark, speed: u64| {
            (speed > 0).then(|| {
                h_flex()
                    .flex_row_dir(cx)
                    .gap(px(2.))
                    .child(icon(mark, 11., cx).text_color(p.text_3))
                    .child(format_speed_precision(speed, 1))
            })
        };
        let limit = Btn::icon("toggle-max-speed", IconName::Gauge, tr("preferences.transfer-settings", cx))
            .selected(is_limited)
            .on_click(|_, _, cx| {
                run_on_core(&core(cx), |core| async move {
                    core.toggle_engine_mode().await
                });
            });
        let row = h_flex().flex_row_dir(cx).min_h(px(28.)).gap(gap::PEER);
        if is_rail {
            return row.child(limit);
        }
        row.w_full()
            .ps(inset::CONTROL, cx)
            .child(
                h_flex()
                    .id("sidebar-speeds")
                    .flex_row_dir(cx)
                    .flex_1()
                    .min_w_0()
                    .gap(gap::PEER)
                    .note(&p)
                    .text_color(p.text_2)
                    .children(speed(IconName::ArrowDown, self.download_speed))
                    .children(speed(IconName::ArrowUp, self.upload_speed)),
            )
            .child(limit)
    }

    fn corner(&self, cx: &App) -> [Btn; 4] {
        let go = |place, id, mark, label: &str| {
            Btn::icon(id, mark, tr(label, cx))
                .selected(self.place == place)
                .on_click(move |_, _, cx| Command::Go(place).send(cx))
        };
        [
            go(Place::Stats, "nav-stats", IconName::ChartColumn, "app.nav-stats"),
            go(Place::Health, "nav-health", IconName::Activity, "app.nav-health"),
            go(Place::Settings, "nav-preferences", IconName::Settings, "app.nav-settings"),
            Btn::icon("nav-about", IconName::Info, tr("app.about", cx))
                .on_click(|_, _, cx| Command::About.send(cx)),
        ]
    }
}

impl RenderOnce for Sidebar {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = Palette::current(cx);
        let is_rail = self.is_rail;
        let add_label = tr("task.new-task", cx);
        let add = if is_rail {
            Btn::icon("sidebar-add-task", IconName::Plus, add_label)
                .height(36.)
                .primary()
        } else {
            Btn::new("sidebar-add-task", add_label)
                .with_icon(IconName::Plus)
                .primary()
        };
        let top = div()
            .window_control_area(WindowControlArea::Drag)
            .w_full()
            .h(HEADER_HEIGHT)
            .flex_shrink_0();
        let groups = v_flex()
            .id("sidebar-places")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(inset::CONTROL)
            .gap(gap::SECTION)
            .when(is_rail, |el| el.items_center())
            .child(add.on_click(|_, _, cx| Command::NewTask(None).send(cx)))
            .child(v_flex().gap(px(2.)).children(self.filters(is_rail, cx)))
            .child(v_flex().gap(px(2.)).children(self.places(is_rail, cx)));
        let corner = if is_rail {
            v_flex().gap(px(2.)).items_center()
        } else {
            h_flex().flex_row_dir(cx).justify_between()
        };
        v_flex()
            .id("sidebar")
            .role(Role::Navigation)
            .w(px(if is_rail { RAIL } else { WIDTH }))
            .h_full()
            .flex_shrink_0()
            .bg(p.surface_1)
            .child(top)
            .child(groups)
            .child(
                v_flex()
                    .w_full()
                    .p(inset::CONTROL)
                    .gap(gap::PEER)
                    .when(is_rail, |el| el.items_center())
                    .child(self.speeds(is_rail, cx))
                    .child(corner.children(self.corner(cx))),
            )
    }
}
