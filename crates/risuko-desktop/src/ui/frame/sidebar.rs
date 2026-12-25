use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex, Selectable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    px, App, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce, Role,
    StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::engine::counts::TaskCounts;
use risuko_core::tasks::TaskFilter;
use risuko_core::utils::format::format_speed_precision;
use risuko_core::utils::speed_limit::EngineMode;

use crate::shell::{Command, Place};
use crate::ui::kit::{drag_area, icon, toast, Btn, NavItem, TextStyle as _, HEADER_HEIGHT};
use crate::ui::shared::{ask_core, prefs, tr};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::Palette;

const WIDTH: f32 = 208.;
// Wide enough for the window buttons of macOS
const RAIL: f32 = if cfg!(target_os = "macos") { 76. } else { 56. };

pub const FILTERS: [(TaskFilter, &str, &str, IconName); 6] = [
    (
        TaskFilter::All,
        "filter-all",
        "task.all",
        IconName::LayoutList,
    ),
    (
        TaskFilter::Active,
        "filter-active",
        "task.active",
        IconName::Download,
    ),
    (
        TaskFilter::Waiting,
        "filter-waiting",
        "task.waiting",
        IconName::Clock,
    ),
    (
        TaskFilter::Completed,
        "filter-complete",
        "task.completed",
        IconName::CircleCheck,
    ),
    (
        TaskFilter::Stopped,
        "filter-stopped",
        "task.stopped",
        IconName::CircleX,
    ),
    (
        TaskFilter::Scheduled,
        "filter-scheduled",
        "task.scheduled",
        IconName::CalendarClock,
    ),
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

type OnFilter = Rc<dyn Fn(TaskFilter, &mut Window, &mut App)>;

#[derive(IntoElement)]
pub struct Sidebar {
    pub place: Place,
    pub filter: TaskFilter,
    pub counts: TaskCounts,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub is_rail: bool,
    pub on_filter: OnFilter,
}

impl Sidebar {
    fn filters(&self, is_rail: bool, cx: &App) -> Vec<NavItem> {
        FILTERS
            .into_iter()
            .map(|(filter, id, label, mark)| {
                let select = self.on_filter.clone();
                NavItem::new(id, tr(label, cx), mark, move |_, window, cx| {
                    select(filter, window, cx)
                })
                .count(count_of(filter, &self.counts))
                .on(self.place == Place::Tasks && self.filter == filter)
                .rail(is_rail)
            })
            .collect()
    }

    fn places(&self, is_rail: bool, cx: &App) -> [NavItem; 2] {
        [
            (Place::Share, "nav-share", "app.nav-share", IconName::Share2),
            (
                Place::Soulseek,
                "nav-soulseek",
                "app.nav-soulseek",
                IconName::Headphones,
            ),
        ]
        .map(|(place, id, label, mark)| {
            NavItem::new(id, tr(label, cx), mark, move |_, _, cx| {
                Command::Go(place).send(cx)
            })
            .on(self.place == place)
            .rail(is_rail)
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
        let limit = Btn::icon(
            "toggle-max-speed",
            IconName::Gauge,
            tr("preferences.transfer-settings", cx),
        )
        .selected(is_limited)
        .on_click(|_, window, cx| {
            ask_core(
                |core| async move { core.toggle_engine_mode().await },
                window,
                cx,
                |answer, window, cx| {
                    if let Err(error) = answer {
                        toast::error(error, window, cx);
                    }
                },
            );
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
            go(
                Place::Stats,
                "nav-stats",
                IconName::ChartColumn,
                "app.nav-stats",
            ),
            go(
                Place::Health,
                "nav-health",
                IconName::Activity,
                "app.nav-health",
            ),
            go(
                Place::Settings,
                "nav-preferences",
                IconName::Settings,
                "app.nav-settings",
            ),
            Btn::icon("nav-about", IconName::Info, tr("app.about", cx))
                .on_click(|_, _, cx| Command::About.send(cx)),
        ]
    }
}

impl RenderOnce for Sidebar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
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
        let top = drag_area("sidebar-drag", window, cx)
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
