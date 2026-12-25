use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, px, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Subscription, Window,
};
use risuko_core::preferences::new_uuid_v4;
use risuko_core::settings::Setting;
use serde_json::{json, Value};

use crate::ui::kit::{switch, text_field, Btn, Group, Row};
use crate::ui::settings::change_one;
use crate::ui::shared::{prefs, tr};
use crate::ui::spacing::{gap, inset};
use crate::ui::system::{pick, Pick};

const LABEL_WIDTH: f32 = 96.;
const FIELDS_WIDTH: f32 = 260.;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Stored {
    id: String,
    pattern: String,
    label: String,
    dir: String,
    is_on: bool,
}

// Every rule gets an id of its own, also one that an older version saved without
fn read(value: Option<&Value>) -> Vec<Stored> {
    let mut seen = HashSet::new();
    let rules = value.and_then(Value::as_array).into_iter().flatten();
    rules
        .map(|rule| {
            let text = |key: &str| {
                let text = rule.get(key).and_then(Value::as_str);
                text.unwrap_or_default().to_string()
            };
            let mut id = text("id");
            if id.is_empty() || !seen.insert(id.clone()) {
                id = new_uuid_v4();
                seen.insert(id.clone());
            }
            Stored {
                id,
                pattern: text("pattern"),
                label: text("label"),
                dir: text("dir"),
                is_on: rule.get("enabled").and_then(Value::as_bool) != Some(false),
            }
        })
        .collect()
}

// A rule with neither a pattern nor a folder does nothing and is left out
fn written(rules: &[Stored]) -> Value {
    let used = rules
        .iter()
        .filter(|rule| !rule.pattern.trim().is_empty() || !rule.dir.trim().is_empty());
    used.map(|rule| {
        json!({
            "id": rule.id,
            "pattern": rule.pattern.trim(),
            "label": rule.label.trim(),
            "dir": rule.dir.trim(),
            "enabled": rule.is_on,
        })
    })
    .collect()
}

struct Rule {
    id: String,
    is_on: bool,
    pattern: Entity<InputState>,
    label: Entity<InputState>,
    dir: Entity<InputState>,
    _typed: [Subscription; 3],
}

impl Rule {
    fn new(stored: Stored, window: &mut Window, cx: &mut Context<RoutingRules>) -> Self {
        let mut line = |text: String, hint: &str| {
            let hint = tr(hint, cx);
            let state = cx.new(|cx| {
                let state = InputState::new(window, cx).placeholder(hint);
                state.default_value(text)
            });
            let typed = cx.subscribe(&state, |view, _, event, cx| {
                if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    view.save(cx);
                }
            });
            (state, typed)
        };
        let (pattern, first) = line(
            stored.pattern,
            "preferences.task-routing-rule-pattern-placeholder",
        );
        let (label, second) = line(
            stored.label,
            "preferences.task-routing-rule-label-placeholder",
        );
        let (dir, third) = line(stored.dir, "preferences.task-routing-rule-dir-placeholder");
        Self {
            id: stored.id,
            is_on: stored.is_on,
            pattern,
            label,
            dir,
            _typed: [first, second, third],
        }
    }

    fn stored(&self, cx: &Context<RoutingRules>) -> Stored {
        let text = |state: &Entity<InputState>| state.read(cx).value().to_string();
        Stored {
            id: self.id.clone(),
            pattern: text(&self.pattern),
            label: text(&self.label),
            dir: text(&self.dir),
            is_on: self.is_on,
        }
    }

    fn is_typing(&self, window: &Window, cx: &Context<RoutingRules>) -> bool {
        let fields = [&self.pattern, &self.label, &self.dir];
        let mut fields = fields.into_iter();
        fields.any(|state| state.focus_handle(cx).is_focused(window))
    }
}

pub struct RoutingRules {
    setting: &'static Setting,
    rules: Vec<Rule>,
    // What the preference held when the fields were last in step with it
    known: Option<Value>,
}

impl RoutingRules {
    pub fn new(setting: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            setting,
            rules: Vec::new(),
            known: None,
        };
        view.load(prefs(cx).get(setting.key).cloned(), window, cx);
        view
    }

    fn load(&mut self, value: Option<Value>, window: &mut Window, cx: &mut Context<Self>) {
        let rules = read(value.as_ref()).into_iter();
        self.rules = rules.map(|rule| Rule::new(rule, window, cx)).collect();
        self.known = value;
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let stored: Vec<_> = self.rules.iter().map(|rule| rule.stored(cx)).collect();
        let value = written(&stored);
        let stored = read(prefs(cx).get(self.setting.key));
        if value == written(&stored) {
            return;
        }
        self.known = Some(value.clone());
        let key = self.setting.key;
        cx.defer(move |cx| change_one(key, value, cx));
        cx.notify();
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let empty = Stored {
            id: new_uuid_v4(),
            is_on: true,
            ..Stored::default()
        };
        let rule = Rule::new(empty, window, cx);
        rule.pattern.update(cx, |line, cx| line.focus(window, cx));
        self.rules.push(rule);
        cx.notify();
    }

    fn remove(&mut self, index: usize, cx: &mut Context<Self>) {
        self.rules.remove(index);
        self.save(cx);
        cx.notify();
    }

    // The first rule that matches wins, so their order matters
    fn swap(&mut self, first: usize, cx: &mut Context<Self>) {
        self.rules.swap(first, first + 1);
        self.save(cx);
        cx.notify();
    }

    fn browse(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.rules.get(index).map(|rule| rule.id.clone()) else {
            return;
        };
        let view = cx.weak_entity();
        pick(Pick::Folder, window, cx, move |paths, window, cx| {
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = view.update(cx, |view, cx| {
                if let Some(rule) = view.rules.iter().find(|rule| rule.id == id) {
                    let path = path.to_string_lossy().into_owned();
                    rule.dir
                        .update(cx, |line, cx| line.set_value(path, window, cx));
                    view.save(cx);
                }
            });
        });
    }

    fn rule(&self, index: usize, rule: &Rule, cx: &mut Context<Self>) -> impl IntoElement {
        let id = |part: &str| SharedString::from(format!("rule-{index}-{part}"));
        let line = |state: &Entity<InputState>, part: &str, cx: &Context<Self>| {
            let name = tr(
                &format!("preferences.task-routing-rule-{part}-placeholder"),
                cx,
            );
            text_field(state, cx).id(id(part)).aria_label(name)
        };
        let view = cx.weak_entity();
        let toggle = switch(
            id("enabled"),
            rule.is_on,
            tr("preferences.task-routing-rules", cx),
            move |on, _, cx| {
                let _ = view.update(cx, |view, cx| {
                    if let Some(rule) = view.rules.get_mut(index) {
                        rule.is_on = on;
                    }
                    view.save(cx);
                    cx.notify();
                });
            },
        );
        let up = Btn::icon(
            id("up"),
            IconName::ArrowUp,
            tr("preferences.rule-move-up", cx),
        )
        .disabled(index == 0)
        .on_click(cx.listener(move |view, _, _, cx| view.swap(index - 1, cx)));
        let down = Btn::icon(
            id("down"),
            IconName::ArrowDown,
            tr("preferences.rule-move-down", cx),
        )
        .disabled(index + 1 == self.rules.len())
        .on_click(cx.listener(move |view, _, _, cx| view.swap(index, cx)));
        let remove = Btn::icon(
            id("remove"),
            IconName::Trash,
            tr("cloudSinks.deleteRule", cx),
        )
        .danger()
        .last()
        .on_click(cx.listener(move |view, _, _, cx| view.remove(index, cx)));
        let browse = Btn::icon(id("browse"), IconName::FolderOpen, tr("app.browse", cx))
            .last()
            .on_click(cx.listener(move |view, _, window, cx| view.browse(index, window, cx)));
        let row = || h_flex().flex_row_dir(cx).w_full().gap(gap::BOUND);
        let buttons = h_flex()
            .flex_row_dir(cx)
            .gap(gap::BOUND)
            .child(up)
            .child(down)
            .child(remove);
        // In a narrow window the buttons move to a line of their own
        let fields = row()
            .flex_1()
            .min_w(px(FIELDS_WIDTH))
            .child(toggle)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(line(&rule.pattern, "pattern", cx)),
            )
            .child(
                div()
                    .w(px(LABEL_WIDTH))
                    .child(line(&rule.label, "label", cx)),
            );
        let first = row()
            .flex_wrap()
            .justify_flex_end()
            .child(fields)
            .child(buttons);
        let second = row()
            .child(div().flex_1().min_w_0().child(line(&rule.dir, "dir", cx)))
            .child(browse);
        v_flex()
            .w_full()
            .px(inset::WELL)
            .py(inset::CONTROL)
            .gap(gap::BOUND)
            .child(first)
            .child(second)
    }
}

impl Render for RoutingRules {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let stored = prefs(cx).get(self.setting.key).cloned();
        if stored != self.known && !self.rules.iter().any(|rule| rule.is_typing(window, cx)) {
            self.load(stored, window, cx);
        }
        let add = Btn::new("rule-add", tr("preferences.task-routing-rule-add", cx))
            .with_icon(IconName::Plus)
            .on_click(cx.listener(|view, _, window, cx| view.add(window, cx)));
        let header = Row::new(tr(self.setting.label, cx))
            .hint(tr(self.setting.hint, cx))
            .control(add);
        let rules: Vec<_> = self
            .rules
            .iter()
            .enumerate()
            .map(|(index, rule)| self.rule(index, rule, cx).into_any_element())
            .collect();
        Group::new().child(header).children(rules)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_without_an_id_of_their_own_get_one_and_empty_rows_are_left_out() {
        let saved = json!([
            { "id": "a", "pattern": "*.iso", "dir": "/iso" },
            { "id": "a", "pattern": "*.mkv", "enabled": false },
            { "label": "nothing to match or move" },
        ]);
        let rules = read(Some(&saved));
        assert_eq!(rules[0].id, "a");
        assert!(rules[0].is_on && !rules[1].is_on);
        assert!(rules[1].id != "a" && !rules[1].id.is_empty());
        let out = written(&rules);
        assert_eq!(out.as_array().map(Vec::len), Some(2));
    }
}
