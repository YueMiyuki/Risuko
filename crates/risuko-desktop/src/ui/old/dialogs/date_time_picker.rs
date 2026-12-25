use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, Icon, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, Anchor, App, Context, Div, Entity, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, StyleRefinement,
    Styled as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::{
    default_schedule_epoch, epoch_from_local_parts, format_local_picker_label, format_month_year,
    local_parts_from_epoch, month_calendar_grid, now_local_parts, shift_month, CalendarCell,
    LocalDateTimeParts,
};
use risuko_core::RisukoCore;

use crate::ui::motion::directional_icon;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, tabular_nums, RisukoPalette};
use crate::ui::widgets::IconBtn;

const WEEKDAYS: [&str; 7] = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PastPolicy {
    Disallow,
    Allow,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ClearPolicy {
    Required,
    Clearable,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TimeClock {
    H12,
    H24,
}

impl TimeClock {
    fn is_24h(self) -> bool {
        self == Self::H24
    }

    fn toggle(self) -> Self {
        match self {
            Self::H12 => Self::H24,
            Self::H24 => Self::H12,
        }
    }

    fn load(core: &RisukoCore) -> Self {
        let path = core.paths.cache_dir.join("time_24h.json");
        match std::fs::read_to_string(path).ok().as_deref().map(str::trim) {
            Some("true") => Self::H24,
            Some("false") => Self::H12,
            _ => {
                if core.i18n().locale() == "en-US" {
                    Self::H12
                } else {
                    Self::H24
                }
            }
        }
    }

    fn save(self, core: &RisukoCore) {
        let _ = std::fs::create_dir_all(&core.paths.cache_dir);
        let path = core.paths.cache_dir.join("time_24h.json");
        let _ = std::fs::write(path, if self.is_24h() { "true" } else { "false" });
    }
}

type DateChangeCb = Box<dyn Fn(Option<u64>, &mut Window, &mut App) + 'static>;

pub struct DateTimePicker {
    core: Arc<RisukoCore>,
    id: SharedString,
    placeholder: SharedString,
    selected: Option<u64>,
    view_year: i32,
    view_month: u32,
    past_policy: PastPolicy,
    clear_policy: ClearPolicy,
    clock: TimeClock,
    open: bool,
    on_change: Option<DateChangeCb>,
}

impl DateTimePicker {
    pub fn new(
        core: Arc<RisukoCore>,
        id: impl Into<SharedString>,
        placeholder: impl Into<SharedString>,
        initial: Option<u64>,
        past_policy: PastPolicy,
        clear_policy: ClearPolicy,
    ) -> Self {
        let parts = initial
            .and_then(local_parts_from_epoch)
            .unwrap_or_else(now_local_parts);
        let clock = TimeClock::load(&core);
        Self {
            core,
            id: id.into(),
            placeholder: placeholder.into(),
            selected: initial,
            view_year: parts.year,
            view_month: parts.month,
            past_policy,
            clear_policy,
            clock,
            open: false,
            on_change: None,
        }
    }

    pub fn on_change(mut self, cb: impl Fn(Option<u64>, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Box::new(cb));
        self
    }

    pub fn value(&self) -> Option<u64> {
        self.selected
    }

    pub fn set_value(&mut self, value: Option<u64>, cx: &mut Context<Self>) {
        self.selected = value;
        if let Some(p) = value.and_then(local_parts_from_epoch) {
            self.view_year = p.year;
            self.view_month = p.month;
        }
        cx.notify();
    }

    fn base_parts(&self) -> LocalDateTimeParts {
        self.selected
            .and_then(local_parts_from_epoch)
            .or_else(|| local_parts_from_epoch(default_schedule_epoch()))
            .unwrap_or_else(now_local_parts)
    }

    fn commit(&mut self, parts: LocalDateTimeParts, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut secs) = epoch_from_local_parts(parts) else {
            return;
        };
        if self.past_policy == PastPolicy::Disallow {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            secs = secs.max(now);
        }
        self.selected = Some(secs);
        if let Some(p) = local_parts_from_epoch(secs) {
            self.view_year = p.year;
            self.view_month = p.month;
        }
        if let Some(cb) = &self.on_change {
            cb(self.selected, window, cx);
        }
        cx.notify();
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = None;
        if let Some(cb) = &self.on_change {
            cb(None, window, cx);
        }
        cx.notify();
    }

    fn pick_day(&mut self, cell: CalendarCell, window: &mut Window, cx: &mut Context<Self>) {
        if cell.is_past {
            return;
        }
        let base = self.base_parts();
        self.commit(
            LocalDateTimeParts {
                year: cell.year,
                month: cell.month,
                day: cell.day,
                hour: base.hour,
                minute: base.minute,
            },
            window,
            cx,
        );
    }

    fn step_hour(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        let mut p = self.base_parts();
        p.hour = (p.hour as i32 + delta).rem_euclid(24) as u32;
        self.commit(p, window, cx);
    }

    fn step_minute(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        let mut p = self.base_parts();
        p.minute = (p.minute as i32 + delta).rem_euclid(60) as u32;
        self.commit(p, window, cx);
    }

    fn toggle_ampm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut p = self.base_parts();
        p.hour = if p.hour >= 12 {
            p.hour - 12
        } else {
            p.hour + 12
        };
        self.commit(p, window, cx);
    }

    fn toggle_clock(&mut self, cx: &mut Context<Self>) {
        self.clock = self.clock.toggle();
        self.clock.save(&self.core);
        cx.notify();
    }

    fn type_hour_digit(&mut self, digit: u32, window: &mut Window, cx: &mut Context<Self>) {
        let mut p = self.base_parts();
        if self.clock.is_24h() {
            let next = (p.hour % 10) * 10 + digit;
            p.hour = if next <= 23 { next } else { digit };
        } else {
            let is_pm = p.hour >= 12;
            let cur12 = match p.hour % 12 {
                0 => 12,
                n => n,
            };
            let next = (cur12 % 10) * 10 + digit;
            let h12 = if (1..=12).contains(&next) {
                next
            } else if digit == 0 {
                12
            } else {
                digit
            };
            p.hour = (h12 % 12) + if is_pm { 12 } else { 0 };
        }
        self.commit(p, window, cx);
    }

    fn type_minute_digit(&mut self, digit: u32, window: &mut Window, cx: &mut Context<Self>) {
        let mut p = self.base_parts();
        let next = (p.minute % 10) * 10 + digit;
        p.minute = if next <= 59 { next } else { digit };
        self.commit(p, window, cx);
    }

    fn shift_view_month(&mut self, delta: i32, cx: &mut Context<Self>) {
        let (y, m) = shift_month(self.view_year, self.view_month, delta);
        self.view_year = y;
        self.view_month = m;
        cx.notify();
    }
}

fn render_month_header(
    entity: Entity<DateTimePicker>,
    view_year: i32,
    view_month: u32,
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let e_prev = entity.clone();
    let e_next = entity;
    h_flex()
        .flex_row_dir(cx)
        .items_center()
        .justify_between()
        .px(inset::CHIP)
        .pb(gap::PEER)
        .child(
            IconBtn::new(
                "dtp-prev-month",
                directional_icon(IconName::ChevronLeft, t.is_rtl()),
            )
            .size_px(26., 14.)
            .tooltip(t.t("app.previous-month"))
            .on_click(move |_, _, cx| {
                e_prev.update(cx, |this, cx| this.shift_view_month(-1, cx));
            })
            .render(palette),
        )
        .child(
            div()
                .text_size(sp(13.))
                .font_medium()
                .text_color(palette.text_1)
                .child(format_month_year(view_year, view_month)),
        )
        .child(
            IconBtn::new(
                "dtp-next-month",
                directional_icon(IconName::ChevronRight, t.is_rtl()),
            )
            .size_px(26., 14.)
            .tooltip(t.t("app.next-month"))
            .on_click(move |_, _, cx| {
                e_next.update(cx, |this, cx| this.shift_view_month(1, cx));
            })
            .render(palette),
        )
}

fn render_calendar_grid(
    entity: Entity<DateTimePicker>,
    view_year: i32,
    view_month: u32,
    selected_parts: Option<LocalDateTimeParts>,
    allow_past: bool,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let cells = month_calendar_grid(view_year, view_month, allow_past);
    let mut header_row = h_flex().flex_row_dir(cx).gap(gap::BOUND);
    for wd in WEEKDAYS {
        header_row = header_row.child(
            div()
                .w(px(30.))
                .py(inset::CHIP)
                .text_center()
                .text_size(sp(11.))
                .text_color(palette.text_3)
                .child(wd),
        );
    }
    let mut col = v_flex().gap(gap::BOUND).child(header_row);
    for week in cells.chunks(7) {
        let mut row = h_flex().flex_row_dir(cx).gap(gap::BOUND);
        for &cell in week {
            let is_selected = selected_parts
                .is_some_and(|p| p.year == cell.year && p.month == cell.month && p.day == cell.day);
            let ent = entity.clone();
            let id = SharedString::from(format!("dtp-d-{}-{}-{}", cell.year, cell.month, cell.day));
            let cell_el = div()
                .id(id)
                .size(px(30.))
                .rounded(px(6.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(sp(12.5))
                .font_features(tabular_nums())
                .when(is_selected, |el| {
                    el.bg(palette.primary)
                        .text_color(palette.primary_fg)
                        .font_medium()
                })
                .when(!is_selected && !cell.is_past, |el| {
                    el.text_color(if cell.in_month {
                        palette.text_1
                    } else {
                        palette.text_3.opacity(0.6)
                    })
                    .cursor_pointer()
                    .hover(|s| s.bg(palette.surface_2))
                })
                .when(cell.is_past, |el| {
                    el.text_color(palette.text_3).opacity(0.3)
                })
                .when(!cell.is_past, |el| {
                    el.on_click(move |_, w, cx| {
                        ent.update(cx, |this, cx| this.pick_day(cell, w, cx));
                    })
                })
                .child(cell.day.to_string());
            row = row.child(cell_el);
        }
        col = col.child(row);
    }
    col
}

fn render_stepper_unit(
    id_prefix: &'static str,
    value_text: String,
    on_dec: impl Fn(&mut Window, &mut App) + 'static,
    on_inc: impl Fn(&mut Window, &mut App) + 'static,
    on_digit: impl Fn(u32, &mut Window, &mut App) + 'static,
    palette: RisukoPalette,
) -> Div {
    let dec_rc = std::rc::Rc::new(on_dec);
    let inc_rc = std::rc::Rc::new(on_inc);
    let dec_k = dec_rc.clone();
    let inc_k = inc_rc.clone();
    h_flex()
        .h(px(28.))
        .rounded(px(6.))
        .border_1()
        .border_color(palette.border_strong)
        .overflow_hidden()
        .items_center()
        .child(
            div()
                .id(SharedString::from(format!("{id_prefix}-dec")))
                .w(px(20.))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(sp(12.))
                .text_color(palette.text_2)
                .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                .on_click(move |_, w, cx| dec_rc(w, cx))
                .child("−"),
        )
        .child(
            div()
                .id(SharedString::from(format!("{id_prefix}-val")))
                .w(px(26.))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .focusable()
                .tab_stop(true)
                .focus(move |s| s.bg(palette.primary_soft).text_color(palette.primary))
                .on_key_down(move |ev: &KeyDownEvent, w, cx| {
                    let key = ev.keystroke.key.as_str();
                    if key == "up" {
                        inc_k(w, cx);
                        cx.stop_propagation();
                    } else if key == "down" {
                        dec_k(w, cx);
                        cx.stop_propagation();
                    } else if key.len() == 1 {
                        if let Some(d) = key.chars().next().and_then(|c| c.to_digit(10)) {
                            on_digit(d, w, cx);
                            cx.stop_propagation();
                        }
                    }
                })
                .text_center()
                .text_size(sp(12.5))
                .font_features(tabular_nums())
                .text_color(palette.text_1)
                .child(value_text),
        )
        .child(
            div()
                .id(SharedString::from(format!("{id_prefix}-inc")))
                .w(px(20.))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(sp(12.))
                .text_color(palette.text_2)
                .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                .on_click(move |_, w, cx| inc_rc(w, cx))
                .child("+"),
        )
}

fn render_time_row(
    entity: Entity<DateTimePicker>,
    parts: LocalDateTimeParts,
    clock: TimeClock,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let is_pm = parts.hour >= 12;
    let display_hour = if clock.is_24h() {
        format!("{:02}", parts.hour)
    } else {
        let h12 = match parts.hour % 12 {
            0 => 12,
            n => n,
        };
        format!("{h12:02}")
    };
    let display_min = format!("{:02}", parts.minute);
    let e_hd = entity.clone();
    let e_hi = entity.clone();
    let e_ht = entity.clone();
    let e_md = entity.clone();
    let e_mi = entity.clone();
    let e_mt = entity.clone();
    let e_ap = entity.clone();
    let e_fmt = entity;
    let hours_and_minutes = h_flex()
        .items_center()
        .gap(gap::BOUND)
        .child(render_stepper_unit(
            "dtp-hr",
            display_hour,
            move |w, cx| e_hd.update(cx, |this, cx| this.step_hour(-1, w, cx)),
            move |w, cx| e_hi.update(cx, |this, cx| this.step_hour(1, w, cx)),
            move |d, w, cx| e_ht.update(cx, |this, cx| this.type_hour_digit(d, w, cx)),
            palette,
        ))
        .child(
            div()
                .text_size(sp(12.))
                .text_color(palette.text_3)
                .child(":"),
        )
        .child(render_stepper_unit(
            "dtp-min",
            display_min,
            move |w, cx| e_md.update(cx, |this, cx| this.step_minute(-1, w, cx)),
            move |w, cx| e_mi.update(cx, |this, cx| this.step_minute(1, w, cx)),
            move |d, w, cx| e_mt.update(cx, |this, cx| this.type_minute_digit(d, w, cx)),
            palette,
        ));
    h_flex()
        .flex_row_dir(cx)
        .mt(gap::PEER)
        .pt(gap::PEER)
        .border_t_1()
        .border_color(palette.border)
        .items_center()
        .gap(gap::BOUND)
        .child(
            Icon::new(IconName::Clock)
                .size(px(13.))
                .text_color(palette.text_3),
        )
        .child(hours_and_minutes)
        .when(!clock.is_24h(), |row| {
            row.child(
                div()
                    .id("dtp-ampm")
                    .h(px(28.))
                    .px(inset::CONTROL)
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.border_strong)
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .text_size(sp(11.))
                    .font_medium()
                    .text_color(palette.text_1)
                    .hover(|s| s.bg(palette.surface_2))
                    .on_click(move |_, w, cx| {
                        e_ap.update(cx, |this, cx| this.toggle_ampm(w, cx));
                    })
                    .child(if is_pm { "PM" } else { "AM" }),
            )
        })
        .child(div().flex_1())
        .child(
            div()
                .id("dtp-clock-fmt")
                .h(px(28.))
                .px(inset::CONTROL)
                .rounded(px(6.))
                .border_1()
                .border_color(palette.border_strong)
                .flex()
                .items_center()
                .cursor_pointer()
                .text_size(sp(11.))
                .font_medium()
                .text_color(palette.text_2)
                .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                .on_click(move |_, _, cx| {
                    e_fmt.update(cx, |this, cx| this.toggle_clock(cx));
                })
                .child(if clock.is_24h() { "24H" } else { "12H" }),
        )
}

impl Render for DateTimePicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let entity = cx.entity();
        let label = self
            .selected
            .map(|secs| format_local_picker_label(secs, self.clock.is_24h()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.placeholder.to_string());
        let has_val = self.selected.is_some();
        let trigger = Button::new(SharedString::from(format!("{}-trig", self.id)))
            .outline()
            .small()
            .w_full()
            .justify_start()
            .icon(Icon::new(IconName::Clock).size(px(14.)))
            .label(label)
            .when(!has_val, |b| b.text_color(palette.text_3));

        let view_year = self.view_year;
        let view_month = self.view_month;
        let selected_parts = self.selected.and_then(local_parts_from_epoch);
        let base_parts = self.base_parts();
        let allow_past = self.past_policy == PastPolicy::Allow;
        let clock = self.clock;
        let open = self.open;
        let e_open = entity.clone();
        let e_body = entity;

        let popover = Popover::new(self.id.clone())
            .anchor(Anchor::TopLeft)
            .open(open)
            .on_open_change(move |next: &bool, _, cx| {
                e_open.update(cx, |this, cx| {
                    this.open = *next;
                    if *next && this.selected.is_none() {
                        if let Some(p) = local_parts_from_epoch(default_schedule_epoch()) {
                            this.view_year = p.year;
                            this.view_month = p.month;
                        }
                    }
                    cx.notify();
                });
            })
            .trigger_style(StyleRefinement::default().w_full())
            .trigger(trigger)
            .content(move |_, _, cx| {
                v_flex()
                    .w(px(236.))
                    .child(render_month_header(
                        e_body.clone(),
                        view_year,
                        view_month,
                        &t,
                        palette,
                        cx,
                    ))
                    .child(render_calendar_grid(
                        e_body.clone(),
                        view_year,
                        view_month,
                        selected_parts,
                        allow_past,
                        palette,
                        cx,
                    ))
                    .child(render_time_row(
                        e_body.clone(),
                        base_parts,
                        clock,
                        palette,
                        cx,
                    ))
            });

        let show_clear = self.clear_policy == ClearPolicy::Clearable && has_val;
        h_flex()
            .flex_row_dir(cx)
            .w_full()
            .items_center()
            .gap(gap::BOUND)
            .child(div().flex_1().min_w_0().child(popover))
            .when(show_clear, |row| {
                let clear_tip = SharedString::from(self.core.i18n().t("app.cancel"));
                row.child(
                    div()
                        .id(SharedString::from(format!("{}-clear", self.id)))
                        .size(px(28.))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_color(palette.text_3)
                        .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                        .tooltip(move |w, cx| Tooltip::new(clear_tip.clone()).build(w, cx))
                        .tooltip_show_delay(Duration::from_millis(300))
                        .on_click(cx.listener(|this, _, w, cx| this.clear(w, cx)))
                        .child(Icon::new(IconName::X).size(px(13.))),
                )
            })
    }
}
