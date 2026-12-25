use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, AppContext as _, Context, Div, Entity, InteractiveElement as _,
    ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    Window,
};
use risuko_core::i18n::I18n;
use risuko_core::runtime_policies::parse_u64;
use risuko_core::utils::format::{bytes_to_size, format_duration_localized};
use risuko_core::utils::seeding_rule::{
    global_seeding_summary, GlobalSeedingKind, GlobalSeedingSummary, SeedingRule, SeedingState,
};
use serde_json::{Map, Value};

use crate::ui::control_input;
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, tabular_nums, RisukoPalette};
use crate::ui::widgets::field_box;

use super::EditTaskView;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SeedingChoice {
    Global,
    Forever,
    Limits,
    None,
}

impl SeedingChoice {
    pub(super) fn from_rule(rule: &SeedingRule) -> Self {
        match rule {
            SeedingRule::FollowGlobal => Self::Global,
            SeedingRule::Forever => Self::Forever,
            SeedingRule::CustomLimits { .. } => Self::Limits,
            SeedingRule::NoSeed => Self::None,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Global => "task.seeding-rule-global",
            Self::Forever => "task.seeding-rule-forever",
            Self::Limits => "task.seeding-rule-limits",
            Self::None => "task.seeding-rule-none",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Forever => "forever",
            Self::Limits => "limits",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UploadKind {
    Bt,
    Ed2k,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SeedingPlace {
    Normal,
    InPlace,
}

pub(super) struct SeedingForm {
    pub choice: SeedingChoice,
    pub initial_choice: SeedingChoice,
    pub ratio_input: Entity<InputState>,
    pub time_input: Entity<InputState>,
    pub initial_ratio: f64,
    pub initial_minutes: u64,
    pub place: SeedingPlace,
    pub upload_kind: UploadKind,
    pub leftover: bool,
    pub touched: bool,
    pub is_seeder: bool,
    pub total_length: u64,
    pub completed_length: u64,
    pub upload_length: u64,
    pub seeding_time_ms: Option<u64>,
}

impl SeedingForm {
    pub(super) fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            choice: SeedingChoice::Global,
            initial_choice: SeedingChoice::Global,
            ratio_input: cx.new(|cx| InputState::new(window, cx).placeholder("0")),
            time_input: cx.new(|cx| InputState::new(window, cx).placeholder("0")),
            initial_ratio: 0.0,
            initial_minutes: 0,
            place: SeedingPlace::Normal,
            upload_kind: UploadKind::Bt,
            leftover: false,
            touched: false,
            is_seeder: false,
            total_length: 0,
            completed_length: 0,
            upload_length: 0,
            seeding_time_ms: None,
        }
    }

    pub(super) fn in_place(&self) -> bool {
        self.place == SeedingPlace::InPlace
    }

    pub(super) fn load_from(
        &mut self,
        state: SeedingState,
        raw_task: &Value,
        upload_kind: UploadKind,
        window: &mut Window,
        cx: &mut App,
    ) {
        let choice = SeedingChoice::from_rule(&state.rule);
        self.choice = choice;
        self.initial_choice = choice;
        self.initial_ratio = state.ratio;
        self.initial_minutes = state.minutes;
        self.place = if state.in_place {
            SeedingPlace::InPlace
        } else {
            SeedingPlace::Normal
        };
        self.upload_kind = upload_kind;
        self.leftover = state.leftover;
        self.touched = false;
        let is_active = raw_task
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s == "active");
        let seeder_flag = raw_task
            .get("seeder")
            .and_then(|v| v.as_bool().or_else(|| v.as_str().map(|s| s == "true")))
            .unwrap_or(false);
        self.is_seeder = is_active && seeder_flag;
        self.total_length = parse_u64(raw_task.get("totalLength"));
        self.completed_length = parse_u64(raw_task.get("completedLength"));
        self.upload_length = parse_u64(raw_task.get("uploadLength"));
        self.seeding_time_ms = raw_task.get("seedingTime").and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        });
        let ratio_str = if state.ratio > 0.0 {
            format!("{}", state.ratio)
        } else {
            "0".to_string()
        };
        let time_str = state.minutes.to_string();
        self.ratio_input
            .update(cx, |s, cx| s.set_value(ratio_str, window, cx));
        self.time_input
            .update(cx, |s, cx| s.set_value(time_str, window, cx));
    }

    pub(super) fn parsed_ratio(&self, cx: &App) -> f64 {
        self.ratio_input
            .read(cx)
            .value()
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v.min(100.0))
            .unwrap_or(0.0)
    }

    pub(super) fn parsed_minutes(&self, cx: &App) -> u64 {
        self.time_input
            .read(cx)
            .value()
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| (v.round() as u64).min(525_600))
            .unwrap_or(0)
    }

    pub(super) fn current_rule(&self, cx: &App) -> SeedingRule {
        match self.choice {
            SeedingChoice::Global => SeedingRule::FollowGlobal,
            SeedingChoice::Forever => SeedingRule::Forever,
            SeedingChoice::Limits => SeedingRule::CustomLimits {
                seed_ratio: self.parsed_ratio(cx),
                seed_time_minutes: self.parsed_minutes(cx),
            },
            SeedingChoice::None => SeedingRule::NoSeed,
        }
    }

    pub(super) fn is_limits_invalid(&self, editable: bool, cx: &App) -> bool {
        editable && self.choice == SeedingChoice::Limits && !self.current_rule(cx).is_valid()
    }

    pub(super) fn is_changed(&self, editable: bool, cx: &App) -> bool {
        if !editable {
            return false;
        }
        if self.choice != self.initial_choice {
            return true;
        }
        if self.leftover && self.touched {
            return true;
        }
        if self.choice != SeedingChoice::Limits {
            return false;
        }
        (self.parsed_ratio(cx) - self.initial_ratio).abs() > 1e-6
            || self.parsed_minutes(cx) != self.initial_minutes
    }

    pub(super) fn select_choice(
        &mut self,
        next: SeedingChoice,
        global: &GlobalSeedingSummary,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.touched = true;
        if next == SeedingChoice::Limits
            && self.parsed_ratio(cx) <= 0.0
            && self.parsed_minutes(cx) == 0
        {
            let from_global = global.ratio > 0.0 || global.minutes > 0;
            let r = if from_global { global.ratio } else { 1.0 };
            let m = if from_global { global.minutes } else { 0 };
            self.ratio_input
                .update(cx, |s, cx| s.set_value(format!("{r}"), window, cx));
            self.time_input
                .update(cx, |s, cx| s.set_value(m.to_string(), window, cx));
        }
        self.choice = next;
    }

    pub(super) fn apply_if_changed(
        &self,
        editable: bool,
        options: &mut Map<String, Value>,
        cx: &App,
    ) {
        if self.is_changed(editable, cx) {
            let rule = self.current_rule(cx);
            rule.apply_to_options(options);
        }
    }

    fn current_ratio(&self) -> f64 {
        if self.total_length == 0 {
            0.0
        } else {
            ((self.upload_length as f64 / self.total_length as f64) * 10_000.0).round() / 10_000.0
        }
    }

    fn seeding_warning(
        &self,
        editable: bool,
        global: &GlobalSeedingSummary,
        t: &I18n,
        cx: &App,
    ) -> Option<String> {
        if !self.is_seeder || !self.is_changed(editable, cx) || self.is_limits_invalid(editable, cx)
        {
            return None;
        }
        let (keep, ratio, minutes) = match self.choice {
            SeedingChoice::Global => (
                global.kind != GlobalSeedingKind::Off,
                global.ratio,
                global.minutes,
            ),
            SeedingChoice::Limits => (true, self.parsed_ratio(cx), self.parsed_minutes(cx)),
            SeedingChoice::None => (false, 0.0, 0),
            SeedingChoice::Forever => (true, 0.0, 0),
        };
        if !keep {
            return Some(t.t("task.seeding-stops-now"));
        }
        let ratio_reached = ratio > 0.0 && self.current_ratio() >= ratio;
        let time_reached = minutes > 0
            && self
                .seeding_time_ms
                .is_some_and(|ms| ms >= minutes.saturating_mul(60_000));
        (ratio_reached || time_reached).then(|| t.t("task.seeding-limit-reached"))
    }
}

fn format_global_seeding_text(summary: &GlobalSeedingSummary, t: &I18n) -> String {
    let key = match summary.kind {
        GlobalSeedingKind::Off => "task.seeding-global-off",
        GlobalSeedingKind::Forever => "task.seeding-global-forever",
        GlobalSeedingKind::Ratio => "task.seeding-global-ratio",
        GlobalSeedingKind::Minutes => "task.seeding-global-minutes",
        GlobalSeedingKind::Both => "task.seeding-global-both",
    };
    t.t_args(
        key,
        &[
            ("ratio", &format!("{}", summary.ratio)),
            ("minutes", &summary.minutes.to_string()),
        ],
    )
}

fn render_radio_option(
    choice: SeedingChoice,
    selected: bool,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<EditTaskView>,
) -> Stateful<Div> {
    let id = SharedString::from(format!("edit-seeding-{}", choice.id()));
    h_flex()
        .id(id)
        .flex_row_dir(cx)
        .items_center()
        .gap(gap::PEER)
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, w, cx| {
            let cfg = this.core.get_config().unwrap_or(Value::Null);
            let global = global_seeding_summary(&cfg);
            this.seeding.select_choice(choice, &global, w, cx);
            cx.notify();
        }))
        .child(
            div()
                .size(px(16.))
                .rounded_full()
                .border_1()
                .border_color(if selected {
                    palette.primary
                } else {
                    palette.border_strong
                })
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |dot| {
                    dot.child(div().size(px(8.)).rounded_full().bg(palette.primary))
                }),
        )
        .child(
            div()
                .text_size(sp(12.))
                .text_color(palette.text_1)
                .child(t.t(choice.key())),
        )
}

pub(super) fn render_seeding_tab(
    view: &EditTaskView,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<EditTaskView>,
) -> Div {
    let s = &view.seeding;
    if s.in_place() {
        return v_flex().child(
            div()
                .text_size(sp(11.5))
                .text_color(palette.text_2)
                .child(paragraph(t.t("task.seeding-in-place-note"))),
        );
    }
    let cfg = view.core.get_config().unwrap_or(Value::Null);
    let global = global_seeding_summary(&cfg);
    let editable = view.show_seeding_tab() && !s.in_place();
    let limits_invalid = s.is_limits_invalid(editable, cx);

    let radios = render_seeding_radios(s, &global, limits_invalid, t, palette, cx);
    let show_status = s.upload_length > 0 || s.is_seeder;
    let not_started = !s.is_seeder && !(s.total_length > 0 && s.completed_length >= s.total_length);
    let ed2k_enabled = cfg
        .get("ed2k-enable-upload")
        .and_then(|v| match v {
            Value::Bool(b) => Some(*b),
            Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "true" | "1" => Some(true),
                "false" | "0" => Some(false),
                _ => None,
            },
            Value::Null | Value::Number(_) | Value::Array(_) | Value::Object(_) => None,
        })
        .unwrap_or(true);
    let ed2k_off = s.upload_kind == UploadKind::Ed2k && !ed2k_enabled;
    let warning = s.seeding_warning(editable, &global, t, cx);

    v_flex()
        .gap(gap::GROUP)
        .child(radios)
        .when(show_status, |col| {
            col.child(render_seeding_stats(s, t, palette, cx))
        })
        .when(not_started, |col| {
            col.child(
                div()
                    .text_size(sp(11.))
                    .text_color(palette.text_3)
                    .child(t.t("task.seeding-applies-after-download")),
            )
        })
        .when(ed2k_off, |col| {
            col.child(
                div()
                    .text_size(sp(11.))
                    .text_color(palette.text_3)
                    .child(paragraph(t.t("task.seeding-ed2k-sharing-off"))),
            )
        })
        .when(s.leftover, |col| {
            col.child(
                div()
                    .text_size(sp(11.))
                    .text_color(palette.text_3)
                    .child(paragraph(t.t("task.seeding-leftover-values"))),
            )
        })
        .when_some(warning, |col, msg| {
            col.child(
                div()
                    .px(inset::WELL)
                    .py(inset::CONTROL)
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.warning.opacity(0.4))
                    .bg(palette.warning_soft)
                    .text_size(sp(11.))
                    .text_color(palette.warning)
                    .child(paragraph(msg)),
            )
        })
}

fn render_seeding_radios(
    s: &SeedingForm,
    global: &GlobalSeedingSummary,
    limits_invalid: bool,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<EditTaskView>,
) -> Div {
    let mut radios = v_flex().gap(gap::GROUP);
    for choice in [
        SeedingChoice::Global,
        SeedingChoice::Forever,
        SeedingChoice::Limits,
        SeedingChoice::None,
    ] {
        let mut block = v_flex().gap(gap::BOUND).child(render_radio_option(
            choice,
            s.choice == choice,
            t,
            palette,
            cx,
        ));
        if choice == SeedingChoice::Global {
            block = block.child(
                div()
                    .ps(px(16.) + gap::PEER, cx)
                    .text_size(sp(11.))
                    .text_color(palette.text_3)
                    .child(format_global_seeding_text(global, t)),
            );
        } else if choice == SeedingChoice::Limits && s.choice == SeedingChoice::Limits {
            block = block.child(
                v_flex()
                    .ps(px(16.) + gap::PEER, cx)
                    .pt(gap::BOUND)
                    .gap(gap::PEER)
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .gap(gap::GROUP)
                            .child(div().flex_1().min_w_0().child(field_box(
                                t.t("preferences.seed-ratio"),
                                control_input(&s.ratio_input, palette, cx),
                                palette,
                            )))
                            .child(div().flex_1().min_w_0().child(field_box(
                                format!(
                                    "{} ({})",
                                    t.t("preferences.seed-time"),
                                    t.t("preferences.seed-time-unit")
                                ),
                                control_input(&s.time_input, palette, cx),
                                palette,
                            ))),
                    )
                    .child(
                        div()
                            .text_size(sp(11.))
                            .text_color(palette.text_3)
                            .child(paragraph(t.t("task.seeding-limits-hint"))),
                    )
                    .when(limits_invalid, |col| {
                        col.child(
                            div()
                                .text_size(sp(11.))
                                .text_color(palette.danger)
                                .child(t.t("task.seeding-limits-required")),
                        )
                    }),
            );
        }
        radios = radios.child(block);
    }
    radios
}

fn render_seeding_stats(s: &SeedingForm, t: &I18n, palette: RisukoPalette, cx: &App) -> Div {
    let seeding_for = s
        .seeding_time_ms
        .map(|ms| format_duration_localized(ms / 1000, t))
        .filter(|v| !v.is_empty());
    let row = |label: String, value: String| {
        h_flex()
            .flex_row_dir(cx)
            .gap(gap::GROUP)
            .text_size(sp(11.))
            .child(div().text_color(palette.text_3).child(label))
            .child(
                div()
                    .font_features(tabular_nums())
                    .text_color(palette.text_1)
                    .child(value),
            )
    };
    v_flex()
        .gap(gap::BOUND)
        .px(inset::WELL)
        .py(inset::CONTROL)
        .rounded(px(6.))
        .border_1()
        .border_color(palette.border)
        .bg(palette.surface_1)
        .child(row(
            t.t("task.task-upload-length"),
            bytes_to_size(s.upload_length),
        ))
        .child(row(
            t.t("task.task-ratio"),
            format!("{:.2}", s.current_ratio()),
        ))
        .when_some(seeding_for, |col, dur| {
            col.child(row(t.t("task.seeding-for"), dur))
        })
}
