use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, px, App, AppContext as _, Context, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Window,
};
use risuko_core::preferences::{
    clamp_usenet_archive_limits, default_usenet_archive_limits, UsenetArchiveLimits,
};
use risuko_core::settings::Setting;
use serde_json::{json, Value};

use super::parts::{at_end, warning, Synced};
use crate::ui::kit::{text_field, toast, unbroken, Btn, Row, TextStyle as _};
use crate::ui::paragraph::paragraph;
use crate::ui::settings::change;
use crate::ui::shared::{i18n, prefs, tr};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::Palette;

const GIB: u64 = 1024 * 1024 * 1024;
const ADJUSTED: &str = "usenet-limits-adjusted";

struct Limit {
    id: &'static str,
    label: &'static str,
    unit: &'static str,
    // How much one unit on screen is in the stored number
    scale: u64,
    least: u64,
    of: fn(&mut UsenetArchiveLimits) -> &mut u64,
}

const LIMITS: [Limit; 6] = [
    Limit {
        id: "usenet-max-entries",
        label: "preferences.usenet-max-entries",
        unit: "preferences.usenet-unit-entries",
        scale: 1,
        least: 1,
        of: |limits| &mut limits.max_entries,
    },
    Limit {
        id: "usenet-max-expanded",
        label: "preferences.usenet-max-expanded",
        unit: "GiB",
        scale: GIB,
        least: GIB,
        of: |limits| &mut limits.max_expanded_bytes,
    },
    Limit {
        id: "usenet-max-entry",
        label: "preferences.usenet-max-entry",
        unit: "GiB",
        scale: GIB,
        least: GIB,
        of: |limits| &mut limits.max_entry_bytes,
    },
    Limit {
        id: "usenet-max-ratio",
        label: "preferences.usenet-max-ratio",
        unit: ": 1",
        scale: 1,
        least: 1,
        of: |limits| &mut limits.max_compression_ratio,
    },
    Limit {
        id: "usenet-free-reserve",
        label: "preferences.usenet-free-space-reserve",
        unit: "GiB",
        scale: GIB,
        least: GIB,
        of: |limits| &mut limits.free_space_reserve_bytes,
    },
    Limit {
        id: "usenet-max-hours",
        label: "preferences.usenet-max-active-time",
        unit: "preferences.usenet-unit-hours",
        scale: 3600,
        least: 1800,
        of: |limits| &mut limits.max_active_seconds,
    },
];

fn shown(value: u64, scale: u64) -> String {
    let amount = format!("{:.2}", value as f64 / scale as f64);
    amount
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
}

impl Limit {
    fn value(&self, mut limits: UsenetArchiveLimits) -> u64 {
        *(self.of)(&mut limits)
    }

    // None when the text is no number; a number outside the range is brought into it
    fn parse(&self, text: &str) -> Option<u64> {
        let amount: f64 = text.trim().parse().ok()?;
        let most = self
            .value(default_usenet_archive_limits())
            .saturating_mul(4);
        let value = (amount * self.scale as f64).round() as u64;
        amount.is_finite().then(|| value.clamp(self.least, most))
    }
}

fn stored(all: &Value) -> UsenetArchiveLimits {
    let defaults = default_usenet_archive_limits();
    let saved = all.get("usenet-archive-limits");
    let complete = saved.map(|saved| clamp_usenet_archive_limits(saved, defaults).0);
    let limits = complete.and_then(|limits| serde_json::from_value(limits).ok());
    limits.unwrap_or(defaults)
}

fn save(limits: UsenetArchiveLimits, cx: &mut App) {
    let patch = json!({ "usenet-archive-limits": limits, ADJUSTED: false });
    let Value::Object(patch) = patch else {
        return;
    };
    cx.defer(move |cx| change(patch, cx));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Summary,
    Editor,
}

pub struct UsenetLimits {
    fields: Vec<Synced<InputState>>,
    view: View,
    _entered: Vec<Subscription>,
}

impl UsenetLimits {
    pub fn new(_: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let limits = stored(prefs(cx).all());
        let mut entered = Vec::new();
        let fields = LIMITS
            .iter()
            .enumerate()
            .map(|(index, limit)| {
                let line = cx.new(|cx| InputState::new(window, cx));
                entered.push(
                    cx.subscribe_in(&line, window, move |view, _, event, window, cx| {
                        if matches!(event, InputEvent::PressEnter { .. }) {
                            view.leave(index, window, cx);
                        }
                    }),
                );
                let value = shown(limit.value(limits), limit.scale);
                Synced::new(line, value, window, cx, move |view, window, cx| {
                    view.leave(index, window, cx);
                })
            })
            .collect();
        // Limits that sync had to lower are shown to be checked
        let view = if prefs(cx).on(ADJUSTED) {
            View::Editor
        } else {
            View::Summary
        };
        // Another tab drops the fields before they can lose the focus
        cx.on_release(|view, cx| {
            for index in 0..LIMITS.len() {
                view.commit(index, cx);
            }
        })
        .detach();
        Self {
            fields,
            view,
            _entered: entered,
        }
    }

    // True when something was typed that changes nothing
    fn commit(&mut self, index: usize, cx: &mut App) -> bool {
        let (Some(field), Some(limit)) = (self.fields.get_mut(index), LIMITS.get(index)) else {
            return false;
        };
        let Some(typed) = field.edited(cx) else {
            return false;
        };
        let mut limits = stored(prefs(cx).all());
        match limit.parse(&typed) {
            Some(value) if value != limit.value(limits) => {
                *(limit.of)(&mut limits) = value;
                save(limits, cx);
                false
            }
            Some(_) | None => true,
        }
    }

    // Such a field shows again what counts
    fn leave(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.commit(index, cx) {
            if let Some(field) = self.fields.get_mut(index) {
                field.revert(window, cx);
            }
        }
        cx.notify();
    }

    fn restore(window: &mut Window, cx: &mut Context<Self>) {
        save(default_usenet_archive_limits(), cx);
        cx.notify();
        let text = tr("preferences.usenet-limits-restored", cx);
        toast::success(text, window, cx);
    }

    fn summary(limits: UsenetArchiveLimits, cx: &Context<Self>) -> String {
        let locale = i18n(cx);
        let size = |bytes| format!("{} GiB", shown(bytes, GIB));
        let first = locale.t_args(
            "preferences.usenet-limits-summary",
            &[
                ("entries", &limits.max_entries.to_string()),
                ("total", &size(limits.max_expanded_bytes)),
                ("perEntry", &size(limits.max_entry_bytes)),
            ],
        );
        let second = locale.t_args(
            "preferences.usenet-limits-secondary-summary",
            &[
                ("ratio", &limits.max_compression_ratio.to_string()),
                ("reserve", &size(limits.free_space_reserve_bytes)),
                ("hours", &shown(limits.max_active_seconds, 3600)),
            ],
        );
        let facts = first.split(" · ").chain(second.split(" · "));
        locale.line(facts.map(unbroken))
    }

    fn editor(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let rows = LIMITS.iter().zip(&self.fields).map(|(limit, field)| {
            let unit = if limit.unit.contains('.') {
                tr(limit.unit, cx)
            } else {
                limit.unit.to_string()
            };
            let line = text_field(&field.state, cx)
                .id(limit.id)
                .aria_label(tr(limit.label, cx))
                .suffix(div().flex_shrink_0().note(&p).child(unit))
                .w(px(128.));
            Row::new(tr(limit.label, cx)).control(line)
        });
        let rows: Vec<_> = rows.collect();
        let restore = Btn::new(
            "usenet-restore-limits",
            tr("preferences.usenet-restore-limits", cx),
        )
        .quiet()
        .on_click(cx.listener(|_, _, window, cx| Self::restore(window, cx)));
        let note = tr("preferences.usenet-limits-hard-cap", cx);
        // Keeping the lowered limits as they are takes the warning away
        let keep = prefs(cx).on(ADJUSTED).then(|| {
            Btn::new("usenet-keep-limits", tr("app.save", cx))
                .primary()
                .on_click(cx.listener(|_, _, _, cx| {
                    save(stored(prefs(cx).all()), cx);
                    cx.notify();
                }))
        });
        let both = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(restore)
            .children(keep);
        let buttons = at_end(both, cx);
        let foot = v_flex()
            .gap(gap::PEER)
            .px(inset::WELL)
            .child(div().note(&p).child(paragraph(note)))
            .child(buttons);
        v_flex().w_full().children(rows).child(foot)
    }
}

impl Render for UsenetLimits {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let prefs = prefs(cx);
        let limits = stored(prefs.all());
        for (limit, field) in LIMITS.iter().zip(&mut self.fields) {
            field.follow(&shown(limit.value(limits), limit.scale), window, cx);
        }
        let is_open = self.view == View::Editor;
        let label: SharedString = tr(
            if is_open {
                "preferences.usenet-hide-limits"
            } else {
                "preferences.usenet-customize-limits"
            },
            cx,
        )
        .into();
        let toggle =
            Btn::new("usenet-toggle-limits", label).on_click(cx.listener(|view, _, _, cx| {
                view.view = match view.view {
                    View::Summary => View::Editor,
                    View::Editor => View::Summary,
                };
                cx.notify();
            }));
        let head =
            Row::new(tr("preferences.usenet-desktop-limits", cx)).hint(Self::summary(limits, cx));
        let mut head = head.control(toggle);
        if prefs.on(ADJUSTED) {
            let text = format!(
                "{} — {}",
                tr("preferences.usenet-limits-adjusted", cx),
                tr("preferences.usenet-limits-adjusted-tips", cx)
            );
            head = head.below(warning(text, cx));
        }
        let editor = is_open.then(|| self.editor(cx));
        v_flex()
            .w_full()
            .gap(gap::BOUND)
            .pb(if is_open { inset::CHIP } else { px(0.) })
            .child(head)
            .children(editor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_limit_stays_within_four_times_the_default() {
        let hours = &LIMITS[5];
        assert_eq!(hours.parse("1.5"), Some(5400));
        assert_eq!(hours.parse("0"), Some(1800));
        assert_eq!(hours.parse("999"), Some(24 * 3600));
        assert_eq!(hours.parse("many"), None);
        assert_eq!(hours.parse("nan"), None);
    }
}
