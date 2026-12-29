use gpui_kit::assets::IconName;
use gpui_kit::base::{LayoutDirection, LogicalStyledExt as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, App, AppContext as _, Context, Entity, EventEmitter, Focusable as _,
    Global, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _,
    WeakEntity, Window,
};
use risuko_core::i18n::ltr_value;
use risuko_core::utils::calendar::{clock_text, month_page, parts_or_now, read_clock, Day, Month};
use risuko_core::utils::format::{epoch_from_local_parts, format_local_datetime, shift_month};

use super::{text_field, Btn, Tabs, TextStyle as _};
use crate::ui::shared::{core, i18n, tr};
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::theme::{focus_ring, sp, tabular_nums, Palette};

const DAY_SIZE: f32 = 32.;
const DAY_SECS: i64 = 86_400;

pub struct TimeChosen;

// One choice of 12 or 24 hours for the whole app
#[derive(Clone, Copy)]
pub struct Clock {
    pub is_24h: bool,
}

impl Global for Clock {}

impl Clock {
    pub fn of(cx: &mut App) -> Self {
        if let Some(clock) = cx.try_global::<Self>() {
            return *clock;
        }
        let saved = std::fs::read_to_string(core(cx).paths.cache_dir.join(CLOCK_FILE));
        let is_24h = match saved.as_deref().map(str::trim) {
            Ok("true") => true,
            Ok("false") => false,
            _ => i18n(cx).locale() != "en-US",
        };
        let clock = Self { is_24h };
        cx.set_global(clock);
        clock
    }

    fn choose(is_24h: bool, cx: &mut App) {
        let folder = core(cx).paths.cache_dir.clone();
        let _ = std::fs::create_dir_all(&folder);
        let _ = std::fs::write(folder.join(CLOCK_FILE), is_24h.to_string());
        cx.set_global(Self { is_24h });
    }
}

// A button with the chosen date and time that opens a calendar
pub struct DateTimeField {
    id: &'static str,
    empty: SharedString,
    at: Option<u64>,
    shown: (i32, u32),
    is_24h: bool,
    is_in_form: bool,
    clock: Entity<InputState>,
    _watched: [Subscription; 2],
}

impl EventEmitter<TimeChosen> for DateTimeField {}

impl DateTimeField {
    pub fn new(
        id: &'static str,
        at: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let clock = cx.new(|cx| InputState::new(window, cx));
        let typed = cx.subscribe_in(&clock, window, |field, _, event, window, cx| match event {
            InputEvent::Change => field.take_typed(window, cx),
            InputEvent::Blur | InputEvent::PressEnter { .. } => field.write_clock(window, cx),
            InputEvent::Focus => {}
        });
        let clocks = cx.observe_global_in::<Clock>(window, |field, window, cx| {
            field.is_24h = Clock::of(cx).is_24h;
            field.write_clock(window, cx);
            cx.notify();
        });
        let field = Self {
            id,
            empty: SharedString::default(),
            at,
            shown: month_of(at),
            is_24h: Clock::of(cx).is_24h,
            is_in_form: false,
            clock,
            _watched: [typed, clocks],
        };
        field.write_clock(window, cx);
        field
    }

    // The text while nothing is chosen; the calendar then also has a button to clear the time
    pub fn may_be_empty(mut self, text: impl Into<SharedString>) -> Self {
        self.empty = text.into();
        self
    }

    // Looks like the fields around it and only takes a time to come
    pub fn in_form(mut self) -> Self {
        self.is_in_form = true;
        self
    }

    pub fn at(&self) -> Option<u64> {
        self.at
    }

    pub fn is_past(&self) -> bool {
        let now = epoch_from_local_parts(parts_or_now(None));
        self.at <= now
    }

    // Also used while the calendar is open, so it keeps the month being looked at and the typing
    pub fn set(&mut self, at: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        if month_of(at) != month_of(self.at) {
            self.shown = month_of(at);
        }
        self.at = at;
        if !self.clock.read(cx).focus_handle(cx).is_focused(window) {
            self.write_clock(window, cx);
        }
        cx.notify();
    }

    fn choose(&mut self, at: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        self.at = at;
        self.shown = month_of(at);
        self.write_clock(window, cx);
        cx.emit(TimeChosen);
        cx.notify();
    }

    fn write_clock(&self, window: &mut Window, cx: &mut Context<Self>) {
        let parts = parts_or_now(self.at);
        let text = clock_text(parts.hour, parts.minute, self.is_24h);
        self.clock
            .update(cx, |clock, cx| clock.set_value(text, window, cx));
    }

    fn take_typed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Some((hour, minute)) = read_clock(&self.clock.read(cx).value()) else {
            return;
        };
        let mut parts = parts_or_now(self.at);
        if (parts.hour, parts.minute) != (hour, minute) {
            (parts.hour, parts.minute) = (hour, minute);
            self.at = epoch_from_local_parts(parts);
            cx.emit(TimeChosen);
            cx.notify();
        }
    }

    fn choose_day(&mut self, day: Day, window: &mut Window, cx: &mut Context<Self>) {
        let mut parts = parts_or_now(self.at);
        (parts.year, parts.month, parts.day) = (day.year, day.month, day.day);
        self.choose(epoch_from_local_parts(parts), window, cx);
    }

    fn turn_page(&mut self, months: i32, cx: &mut Context<Self>) {
        self.shown = shift_month(self.shown.0, self.shown.1, months);
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let forward = if LayoutDirection::global(cx).is_rtl() {
            -1
        } else {
            1
        };
        let days = match event.keystroke.key.as_str() {
            "left" => -forward,
            "right" => forward,
            "up" => -7,
            "down" => 7,
            "pageup" => return self.turn_page(-1, cx),
            "pagedown" => return self.turn_page(1, cx),
            _ => return,
        };
        cx.stop_propagation();
        let from = self
            .at
            .or_else(|| epoch_from_local_parts(parts_or_now(None)));
        let to = from.and_then(|at| at.checked_add_signed(days * DAY_SECS));
        self.choose(to, window, cx);
    }

    fn label(&self, cx: &App) -> SharedString {
        let Some(at) = self.at else {
            return self.empty.clone();
        };
        let parts = parts_or_now(Some(at));
        let text = format_local_datetime(at);
        let date = text.split(' ').next().unwrap_or_default();
        let clock = clock_text(parts.hour, parts.minute, self.is_24h);
        ltr_value(i18n(cx).locale(), &format!("{date}  {clock}")).into()
    }
}

fn month_of(at: Option<u64>) -> (i32, u32) {
    let parts = parts_or_now(at);
    (parts.year, parts.month)
}

const CLOCK_FILE: &str = "time_24h.json";

struct Calendar {
    field: WeakEntity<DateTimeField>,
    month: Month,
    shown: u32,
    chosen: Option<(i32, u32, u32)>,
    clock: Entity<InputState>,
    is_24h: bool,
    is_in_form: bool,
    can_clear: bool,
}

type Act = fn(&mut DateTimeField, &mut Window, &mut Context<DateTimeField>);

impl Calendar {
    fn act(&self, act: Act) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static {
        let field = self.field.clone();
        move |_, window, cx| {
            let _ = field.update(cx, |field, cx| act(field, window, cx));
        }
    }

    fn day(&self, day: Day, p: Palette) -> impl IntoElement {
        let field = self.field.clone();
        let is_chosen = self.chosen == Some((day.year, day.month, day.day));
        let is_off = self.is_in_form && day.is_past;
        let color = match (is_chosen, day.is_today) {
            (true, _) => p.primary_fill.label,
            (false, true) => p.primary,
            _ if is_off || day.month != self.shown => p.text_3,
            _ => p.text_1,
        };
        let id = format!("day-{}-{:02}-{:02}", day.year, day.month, day.day);
        h_flex()
            .id(SharedString::from(id))
            .role(Role::Button)
            .aria_label(format!("{}-{:02}-{:02}", day.year, day.month, day.day))
            .size(px(DAY_SIZE))
            .justify_center()
            .rounded_full()
            .text_size(sp(13.))
            .font_features(tabular_nums())
            .text_color(color)
            .when(is_chosen, |el| el.bg(p.primary_fill.rest).font_medium())
            .when(is_off, |el| el.opacity(0.5))
            .when(!is_off, |el| {
                el.cursor_pointer()
                    .when(!is_chosen, |el| el.hover(move |s| s.bg(p.fill)))
                    .on_click(move |_, window, cx| {
                        let _ = field.update(cx, |field, cx| field.choose_day(day, window, cx));
                    })
            })
            .child(day.day.to_string())
            .test_support()
    }

    fn view(&self, cx: &App) -> AnyElement {
        let p = Palette::current(cx);
        let field = self.field.clone();
        let head = h_flex()
            .flex_row_dir(cx)
            .justify_between()
            .child(
                Btn::icon(
                    "month-before",
                    IconName::ChevronLeft,
                    tr("app.previous-month", cx),
                )
                .on_click(self.act(|field, _, cx| field.turn_page(-1, cx))),
            )
            .child(div().heading(&p).child(self.month.title.clone()))
            .child(
                Btn::icon(
                    "month-after",
                    IconName::ChevronRight,
                    tr("app.next-month", cx),
                )
                .on_click(self.act(|field, _, cx| field.turn_page(1, cx))),
            );
        let weekdays = self.month.weekdays.iter().map(|name| {
            h_flex()
                .w(px(DAY_SIZE))
                .justify_center()
                .text_size(sp(11.))
                .text_color(p.text_3)
                .child(name.clone())
        });
        let weeks = self.month.days.chunks(7).map(|week| {
            let days = week.iter().map(|day| self.day(*day, p));
            h_flex().flex_row_dir(cx).children(days)
        });
        let grid = v_flex()
            .id("calendar-days")
            .focusable()
            .tab_stop(true)
            .p(inset::CHIP)
            .m(-inset::CHIP)
            .rounded(radius::CONTROL)
            .focus_visible(move |s| focus_ring(s, p.primary))
            .on_key_down(move |event, window, cx| {
                let _ = field.update(cx, |field, cx| field.on_key(event, window, cx));
            })
            .children(weeks);
        let clock = Tabs::new(self.is_24h, |is_24h, _, cx| Clock::choose(is_24h, cx));
        let time = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(
                div()
                    .flex_1()
                    .child(text_field(&self.clock, cx).id("calendar-clock")),
            )
            .child(
                clock
                    .segments()
                    .tab("clock-12", "12 h", false)
                    .tab("clock-24", "24 h", true),
            );
        v_flex()
            .p(inset::CONTROL)
            .gap(gap::PEER)
            .child(head)
            .child(
                v_flex()
                    .gap(gap::BOUND)
                    .child(h_flex().flex_row_dir(cx).children(weekdays))
                    .child(grid),
            )
            .child(time)
            .when(self.can_clear, |el| {
                el.child(
                    Btn::new("calendar-clear", tr("app.clear", cx))
                        .quiet()
                        .on_click(self.act(|field, window, cx| field.choose(None, window, cx))),
                )
            })
            .into_any_element()
    }
}

impl Render for DateTimeField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let calendar = Calendar {
            field: cx.weak_entity(),
            month: month_page(self.shown.0, self.shown.1, &i18n(cx)),
            shown: self.shown.1,
            chosen: self.at.map(|at| {
                let parts = parts_or_now(Some(at));
                (parts.year, parts.month, parts.day)
            }),
            clock: self.clock.clone(),
            is_24h: self.is_24h,
            is_in_form: self.is_in_form,
            can_clear: self.at.is_some() && !self.empty.is_empty(),
        };
        let label = self.label(cx);
        let trigger = if self.is_in_form {
            Btn::field(self.id, label, IconName::CalendarClock)
        } else {
            Btn::new(self.id, label).with_icon(IconName::CalendarClock)
        };
        Popover::new(SharedString::from(format!("{}-calendar", self.id)))
            .trigger(trigger)
            .content(move |state, _, cx| {
                if state.is_open() {
                    calendar.view(cx)
                } else {
                    div().into_any_element()
                }
            })
    }
}
