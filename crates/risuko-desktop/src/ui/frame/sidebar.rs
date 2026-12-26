use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::native_menu::NativeMenu;
use gpui_kit::component::{h_flex, v_flex, Selectable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    px, App, Div, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce, Role,
    StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::engine::counts::TaskCounts;
use risuko_core::tasks::TaskFilter;
use risuko_core::utils::speed_limit::EngineMode;

use crate::shell::{Command, Place};
use crate::ui::kit::{
    drag_area, menu_button, Btn, MenuItems as _, NavItem, TextStyle as _, HEADER_HEIGHT,
};
use crate::ui::shared::{prefs, speed_limit, speed_text, tr};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, Palette};

const WIDTH: f32 = 208.;
// Below these heights the places move closer together
const WIDE_NEEDS: f32 = 448.;
const RAIL_NEEDS: f32 = 544.;
// Wide enough for the window buttons of macOS
const RAIL: f32 = if cfg!(target_os = "macos") { 76. } else { 56. };

const FILTERS: [(TaskFilter, &str, &str, IconName); 6] = [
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

pub fn place_of(filter: TaskFilter) -> usize {
    let mut filters = FILTERS.iter();
    filters
        .position(|(other, ..)| *other == filter)
        .unwrap_or(0)
}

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

// Narrow or low windows leave less room
#[derive(Clone, Copy)]
struct Room {
    is_rail: bool,
    is_low: bool,
}

impl Room {
    fn list(self, places: impl IntoIterator<Item = NavItem>) -> Div {
        let places = places.into_iter().map(|place| place.rail(self.is_rail));
        let between = if self.is_low { px(0.) } else { gap::BOUND };
        v_flex().gap(between).children(places)
    }
}

impl Sidebar {
    fn filters(&self, cx: &App) -> Vec<NavItem> {
        FILTERS
            .into_iter()
            .map(|(filter, id, label, mark)| {
                let select = self.on_filter.clone();
                NavItem::new(id, tr(label, cx), mark, move |_, window, cx| {
                    select(filter, window, cx)
                })
                .count(count_of(filter, &self.counts))
                .on(self.place == Place::Tasks && self.filter == filter)
            })
            .collect()
    }

    fn places(&self, cx: &App) -> [NavItem; 2] {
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
        })
    }

    fn speeds(&self, is_rail: bool, cx: &App) -> impl IntoElement {
        let p = Palette::current(cx);
        let is_limited = prefs(cx).engine_mode() == EngineMode::Limit;
        let speed = |arrow, speed| (speed > 0).then(|| speed_text(arrow, speed, cx));
        let name = tr("preferences.speed-limit-enabled", cx);
        let limit = match speed_limit(cx).filter(|_| is_limited) {
            Some(limit) if !is_rail => Btn::new("toggle-max-speed", limit)
                .with_icon(IconName::Gauge)
                .quiet()
                .small()
                .tip(name),
            Some(limit) => {
                let name = format!("{name}: {limit}");
                Btn::icon("toggle-max-speed", IconName::Gauge, name)
            }
            None => Btn::icon("toggle-max-speed", IconName::Gauge, name),
        };
        let limit = limit
            .selected(is_limited)
            .on_click(|_, _, cx| Command::ToggleSpeedLimit.send(cx));
        let row = h_flex().flex_row_dir(cx).min_h(px(28.)).gap(gap::PEER);
        if is_rail {
            return row.child(limit);
        }
        row.w_full()
            .ps(inset::CONTROL, cx)
            .child(
                // The two stand above each other, so that the limit fits beside them
                v_flex()
                    .id("sidebar-speeds")
                    .flex_1()
                    .min_w_0()
                    .note(&p)
                    .line_height(sp(14.))
                    .text_color(p.text_2)
                    .text_start(cx)
                    .children(speed("↓", self.download_speed))
                    .children(speed("↑", self.upload_speed)),
            )
            .child(limit)
    }

    // The corner of a low rail
    fn more(&self, cx: &App) -> impl IntoElement {
        let is_limited = prefs(cx).engine_mode() == EngineMode::Limit;
        let more = Btn::icon("nav-more", IconName::Ellipsis, tr("task.more-actions", cx))
            .selected(matches!(self.place, Place::Stats | Place::Health));
        menu_button(more, move |_, cx| {
            let limit = tr("preferences.speed-limit-enabled", cx);
            NativeMenu::new()
                .choice(limit, is_limited, Command::ToggleSpeedLimit)
                .separator()
                .pick(tr("app.nav-stats", cx), Command::Go(Place::Stats))
                .pick(tr("app.nav-health", cx), Command::Go(Place::Health))
                .pick(tr("app.about", cx), Command::About)
        })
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
        let needed = if is_rail { RAIL_NEEDS } else { WIDE_NEEDS };
        let is_low = window.viewport_size().height < px(needed);
        let room = Room { is_rail, is_low };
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
            .child(room.list(self.filters(cx)))
            .child(room.list(self.places(cx)));
        let [stats, health, settings, about] = self.corner(cx);
        let corner = if !is_rail {
            let corner = h_flex().flex_row_dir(cx).justify_between();
            corner.children([stats, health, settings, about])
        } else if is_low {
            let corner = v_flex().gap(gap::BOUND).items_center();
            corner.child(self.more(cx)).child(settings)
        } else {
            let corner = v_flex().gap(gap::BOUND).items_center();
            corner.children([stats, health, settings, about])
        };
        let speeds = (!is_rail || !is_low).then(|| self.speeds(is_rail, cx));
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
                    .children(speeds)
                    .child(corner),
            )
    }
}
