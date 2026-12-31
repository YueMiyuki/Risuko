use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::{LayoutDirection, LogicalStyledExt as _};
use gpui_kit::component::native_menu::NativeMenu;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, Selectable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, img, px, App, Div, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::engine::counts::TaskCounts;
use risuko_core::i18n::ltr_value;
use risuko_core::tasks::TaskFilter;
use risuko_core::utils::format::format_speed;
use risuko_core::utils::speed_limit::EngineMode;

use crate::shell::{Command, Place};
use crate::ui::kit::{
    drag_area, icon, menu_button, Btn, KeyPress as _, MenuItems as _, NavItem, TextStyle as _,
    HEADER_HEIGHT, TIP_DELAY,
};
use crate::ui::prefs::SidebarStyle;
use crate::ui::shared::{i18n, prefs, speed_limit, speed_text, tr};
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::theme::{sp, Palette};

const WIDTH: f32 = 208.;
const CLASSIC_WIDTH: f32 = 240.;
// Clears macOS traffic lights at (18, 18) while keeping the logo aligned below them
const TRAFFIC_LIGHTS_TOP: f32 = 40.;
// Below these heights the places move closer together
const WIDE_NEEDS: f32 = 468.;
const RAIL_NEEDS: f32 = 564.;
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
    style: SidebarStyle,
}

impl Room {
    fn list(self, places: impl IntoIterator<Item = NavItem>) -> Div {
        let accent = self.style == SidebarStyle::Classic;
        let places = places
            .into_iter()
            .map(|place| place.rail(self.is_rail).accent_fill(accent));
        let between = if self.is_low { px(0.) } else { gap::BOUND };
        v_flex().gap(between).children(places)
    }
}

fn brand_header(is_rail: bool, window: &mut Window, cx: &mut App) -> impl IntoElement {
    let p = Palette::current(cx);
    let under_traffic_lights = cfg!(target_os = "macos") && !LayoutDirection::global(cx).is_rtl();
    let row = h_flex()
        .id("sidebar-brand")
        .flex_row_dir(cx)
        .w_full()
        .items_center()
        .gap(gap::PEER)
        .when(under_traffic_lights, |el| {
            el.pt(px(TRAFFIC_LIGHTS_TOP)).pb(inset::WELL)
        })
        .when(!under_traffic_lights, |el| el.h(HEADER_HEIGHT))
        .when(is_rail, |el| el.justify_center())
        .when(!is_rail, |el| el.px(inset::CARD))
        .child(img("logo.svg").size(px(20.)).flex_shrink_0())
        .when(!is_rail, |el| {
            el.child(
                div()
                    .text_size(sp(13.))
                    .font_semibold()
                    .text_color(p.text_1)
                    .child("Risuko"),
            )
            .child(
                div()
                    .note(&p)
                    .text_size(sp(11.))
                    .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
            )
        })
        .test_support();
    drag_area("sidebar-drag", window, cx)
        .w_full()
        .flex_shrink_0()
        .child(row)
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

    fn places(&self, style: SidebarStyle, cx: &App) -> Vec<NavItem> {
        let mut specs = vec![
            (Place::Share, "nav-share", "app.nav-share", IconName::Share2),
            (
                Place::Soulseek,
                "nav-soulseek",
                "app.nav-soulseek",
                IconName::Headphones,
            ),
        ];
        if style == SidebarStyle::Classic {
            specs.push((
                Place::Health,
                "nav-health",
                "app.nav-health",
                IconName::Activity,
            ));
        }
        specs
            .into_iter()
            .map(|(place, id, label, mark)| {
                NavItem::new(id, tr(label, cx), mark, move |_, _, cx| {
                    Command::Go(place).send(cx)
                })
                .on(self.place == place)
            })
            .collect()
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

    fn speed_card(&self, cx: &App) -> impl IntoElement {
        let p = Palette::current(cx);
        let is_limited = prefs(cx).engine_mode() == EngineMode::Limit;
        let base_tip = tr("preferences.speed-limit-enabled", cx);
        let tip: SharedString = match speed_limit(cx).filter(|_| is_limited) {
            Some(limit) => format!("{base_tip}: {limit}").into(),
            None => base_tip.into(),
        };
        let locale = i18n(cx).locale();
        let stat = |mark: IconName, bps: u64| {
            h_flex()
                .flex_row_dir(cx)
                .w_full()
                .min_w_0()
                .items_center()
                .gap(gap::BOUND)
                .note(&p)
                .line_height(sp(16.))
                .text_color(p.text_2)
                .child(icon(mark, 12., cx).text_color(p.text_3))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .child(ltr_value(locale, &format_speed(bps))),
                )
        };
        let mode_label = tr(
            if is_limited {
                "app.speed-mode-limit"
            } else {
                "app.speed-mode-max"
            },
            cx,
        );
        let mode_pill = h_flex()
            .id("toggle-max-speed")
            .role(Role::Button)
            .aria_label(tip.clone())
            .aria_selected(is_limited)
            .min_w(px(44.))
            .h(px(24.))
            .px(inset::CONTROL)
            .rounded(radius::inside(radius::CONTROL, inset::CHIP))
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .text_size(sp(10.5))
            .font_semibold()
            .bg(if is_limited {
                p.primary_soft
            } else {
                p.surface_2
            })
            .text_color(if is_limited { p.primary } else { p.text_2 })
            .key_press(&p)
            .hover(move |s| {
                if is_limited {
                    s.bg(p.primary_soft).text_color(p.primary)
                } else {
                    s.bg(p.fill_hover).text_color(p.text_1)
                }
            })
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .tooltip_show_delay(TIP_DELAY)
            .on_click(|_, _, cx| Command::ToggleSpeedLimit.send(cx))
            .child(mode_label)
            .test_support();
        h_flex()
            .id("sidebar-speed-card")
            .flex_row_dir(cx)
            .w_full()
            .px(inset::CONTROL)
            .py(inset::CHIP)
            .rounded(radius::CONTROL)
            .bg(p.bg)
            .border_1()
            .border_color(p.border)
            .items_center()
            .gap(gap::PEER)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(stat(IconName::ArrowDown, self.download_speed))
                    .child(stat(IconName::ArrowUp, self.upload_speed)),
            )
            .child(mode_pill)
            .test_support()
    }

    // The corner of a low rail
    fn more(&self, style: SidebarStyle, cx: &App) -> impl IntoElement {
        let is_limited = prefs(cx).engine_mode() == EngineMode::Limit;
        let is_selected = self.place == Place::Stats
            || (style == SidebarStyle::Modern && self.place == Place::Health);
        let more = Btn::icon("nav-more", IconName::Ellipsis, tr("task.more-actions", cx))
            .selected(is_selected);
        menu_button(more, move |_, cx| {
            let limit = tr("preferences.speed-limit-enabled", cx);
            let mut menu = NativeMenu::new()
                .choice(limit, is_limited, Command::ToggleSpeedLimit)
                .separator()
                .pick(tr("app.nav-stats", cx), Command::Go(Place::Stats));
            if style == SidebarStyle::Modern {
                menu = menu.pick(tr("app.nav-health", cx), Command::Go(Place::Health));
            }
            menu.pick(tr("app.about", cx), Command::About)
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

    fn classic_bottom(&self, room: Room, cx: &App) -> Div {
        let items = [
            NavItem::new(
                "nav-stats",
                tr("app.nav-stats", cx),
                IconName::ChartColumn,
                |_, _, cx| Command::Go(Place::Stats).send(cx),
            )
            .on(self.place == Place::Stats),
            NavItem::new(
                "nav-preferences",
                tr("app.nav-settings", cx),
                IconName::Settings,
                |_, _, cx| Command::Go(Place::Settings).send(cx),
            )
            .on(self.place == Place::Settings),
            NavItem::new(
                "nav-about",
                tr("app.about", cx),
                IconName::Info,
                |_, _, cx| Command::About.send(cx),
            ),
        ];
        room.list(items)
    }

    fn footer(&self, room: Room, cx: &App) -> Div {
        let mut foot = v_flex()
            .w_full()
            .p(inset::CONTROL)
            .gap(gap::PEER)
            .when(room.is_rail, |el| el.items_center());
        if room.style == SidebarStyle::Classic && !room.is_rail {
            return foot
                .child(self.speed_card(cx))
                .child(self.classic_bottom(room, cx));
        }
        let [stats, health, settings, about] = self.corner(cx);
        let corner = if !room.is_rail {
            h_flex()
                .flex_row_dir(cx)
                .justify_between()
                .children([stats, health, settings, about])
        } else if room.is_low {
            v_flex()
                .gap(gap::BOUND)
                .items_center()
                .child(self.more(room.style, cx))
                .child(settings)
        } else if room.style == SidebarStyle::Classic {
            self.classic_bottom(room, cx).items_center()
        } else {
            v_flex()
                .gap(gap::BOUND)
                .items_center()
                .children([stats, health, settings, about])
        };
        let speeds = (!room.is_rail || !room.is_low).then(|| self.speeds(room.is_rail, cx));
        foot = foot.children(speeds).child(corner);
        foot
    }
}

impl RenderOnce for Sidebar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = Palette::current(cx);
        let layout = prefs(cx).ui_layout();
        let is_rail = self.is_rail;
        let needed = if is_rail { RAIL_NEEDS } else { WIDE_NEEDS };
        let is_low = window.viewport_size().height < px(needed);
        let room = Room {
            is_rail,
            is_low,
            style: layout.sidebar,
        };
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
        let groups = v_flex()
            .id("sidebar-places")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(inset::CONTROL)
            .gap(if is_low { gap::PEER } else { gap::SECTION })
            .when(is_rail, |el| el.items_center())
            .child(add.on_click(|_, _, cx| Command::NewTask(None).send(cx)))
            .child(room.list(self.filters(cx)))
            .child(room.list(self.places(layout.sidebar, cx)));
        let width = if is_rail {
            RAIL
        } else if layout.sidebar == SidebarStyle::Classic {
            CLASSIC_WIDTH
        } else {
            WIDTH
        };
        v_flex()
            .id("sidebar")
            .role(Role::Navigation)
            .w(px(width))
            .h_full()
            .flex_shrink_0()
            .bg(p.surface_1)
            .when(layout.chrome_borders, |el| {
                el.border_e(px(1.), cx).border_color(p.border)
            })
            .child(brand_header(is_rail, window, cx))
            .child(groups)
            .child(self.footer(room, cx))
    }
}
