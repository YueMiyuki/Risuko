use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::{IndexPath, LogicalStyledExt as _};
use gpui_kit::component::h_flex;
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::select::{SearchableVec, SelectEvent, SelectState};
use gpui_kit::{
    div, px, AnyElement, App, AppContext as _, Context, Div, ElementId, Entity, Focusable as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window,
};
use risuko_core::i18n::AVAILABLE_LOCALES;
use risuko_core::preferences::{random_port_in_range, random_secret_token};
use risuko_core::settings::{join_speed, split_speed, Kind, Refused, Setting};
use serde_json::Value;

use super::save::change;
use crate::ui::kit::{
    code_area, picker, problem, switch, text_field, Btn, Choice, Row, Tabs, TextStyle as _,
};
use crate::ui::shared::{i18n, prefs, tr};
use crate::ui::spacing::gap;
use crate::ui::system::{copy, open_log_folder, pick, Pick};
use crate::ui::theme::Palette;

const LOG_FOLDER: &str = "log-dir-override";
const WIDE: f32 = 260.;
const NARROW: f32 = 128.;
// Up to this many letters the choices stand next to each other
const MAX_SEGMENT_LETTERS: usize = 34;

type Options = SearchableVec<Choice<String>>;
type Choices = SelectState<Options>;

enum Control {
    None,
    Line(Entity<InputState>),
    Area(Entity<TextareaState>),
    Picker(Entity<Choices>),
}

pub struct SettingRow {
    setting: &'static Setting,
    control: Control,
    // What the control shows while nobody types in it
    known: String,
    speed_unit: char,
    problem: Option<&'static str>,
    hiding: Option<Task<()>>,
    _changed: Option<Subscription>,
}

impl SettingRow {
    pub fn new(setting: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Another tab drops the field before it can lose the focus
        cx.on_release(Self::keep_typed).detach();
        let text = setting.text(prefs(cx).all());
        let (control, changed) = control_for(setting, &text, window, cx);
        Self {
            setting,
            control,
            speed_unit: split_speed(&text).1,
            known: text,
            problem: None,
            hiding: None,
            _changed: changed,
        }
    }

    fn typed(&self, cx: &App) -> Option<String> {
        let text = match &self.control {
            Control::Line(state) => state.read(cx).value(),
            Control::Area(state) => state.read(cx).value(),
            Control::None | Control::Picker(_) => return None,
        };
        Some(text.to_string())
    }

    fn show(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let shown = field_text(self.setting.kind, &text);
        match &self.control {
            Control::Line(state) => {
                state.update(cx, |state, cx| state.set_value(shown, window, cx));
            }
            Control::Area(state) => {
                state.update(cx, |state, cx| state.set_value(shown, window, cx));
            }
            Control::Picker(state) => {
                state.update(cx, |state, cx| state.set_selected_value(&shown, window, cx));
            }
            Control::None => {}
        }
        if self.setting.kind == Kind::Speed && split_speed(&text).0 > 0 {
            self.speed_unit = split_speed(&text).1;
        }
        self.known = text;
    }

    // Shows a value that changed elsewhere, but never while the user types
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.setting.text(prefs(cx).all());
        let is_typing = match &self.control {
            Control::Line(state) => state.focus_handle(cx).is_focused(window),
            Control::Area(state) => state.focus_handle(cx).is_focused(window),
            Control::None | Control::Picker(_) => false,
        };
        if text != self.known && !is_typing {
            self.show(text, window, cx);
        }
    }

    // What the user typed over the shown value, as the setting reads it
    fn entered(&self, cx: &App) -> Option<String> {
        let typed = self.typed(cx)?;
        if typed == field_text(self.setting.kind, &self.known) {
            return None;
        }
        Some(if self.setting.kind == Kind::Speed {
            format!("{typed}{}", self.speed_unit)
        } else {
            typed
        })
    }

    fn commit_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.entered(cx) {
            self.commit(&text, window, cx);
        } else if !matches!(self.control, Control::None | Control::Picker(_)) {
            self.problem = None;
            cx.notify();
        }
    }

    fn keep_typed(&mut self, cx: &mut App) {
        let value = self.entered(cx).map(|text| self.setting.parse(&text));
        if let Some(Ok(value)) = value {
            let patch = self.setting.patch(value);
            cx.defer(move |cx| change(patch, cx));
        }
    }

    fn commit(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.problem = None;
        match self.setting.parse(text) {
            Ok(value) => {
                let patch = self.setting.patch(value);
                let saved = self.setting.text(&Value::Object(patch.clone()));
                self.show(saved, window, cx);
                cx.defer(move |cx| change(patch, cx));
            }
            Err(Refused::Unreadable) => self.show(self.known.clone(), window, cx),
            Err(Refused::Problem(key)) => self.problem = Some(key),
        }
        cx.notify();
    }

    fn generate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let kind = self.setting.kind;
        let made = if let Kind::Port { random, .. } | Kind::Ports { random, .. } = kind {
            random_port_in_range(random.0, random.1).to_string()
        } else {
            random_secret_token()
        };
        self.commit(&made, window, cx);
        if let (Kind::Secret { .. }, Control::Line(state)) = (kind, &self.control) {
            let state = state.clone();
            state.update(cx, |state, cx| state.set_masked(false, window, cx));
            self.hiding = Some(cx.spawn_in(window, async move |_, cx| {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let _ = cx.update(|window, cx| {
                    state.update(cx, |state, cx| state.set_masked(true, window, cx));
                });
            }));
        }
    }

    fn id(&self, part: &str) -> ElementId {
        SharedString::from(format!("pref-{}{part}", self.setting.key)).into()
    }

    fn side_control(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let label = tr(self.setting.label, cx);
        let line = match &self.control {
            Control::Line(state) => Some(
                text_field(state, cx)
                    .id(self.id(""))
                    .aria_label(label.clone()),
            ),
            Control::None | Control::Area(_) | Control::Picker(_) => None,
        };
        match self.setting.kind {
            Kind::Switch | Kind::Either { .. } => {
                let row = cx.weak_entity();
                let control = switch(
                    self.id(""),
                    self.known == "true",
                    label,
                    move |on, window, cx| {
                        let _ = row.update(cx, |row, cx| row.commit(&on.to_string(), window, cx));
                    },
                );
                Some(control.into_any_element())
            }
            Kind::Number { unit, .. } => Some(with_unit(line?, unit, cx)),
            Kind::LowestSpeed { .. } => {
                Some(with_unit(line?, "preferences.low-speed-threshold-unit", cx))
            }
            Kind::Decimal { .. } => Some(line?.w(px(NARROW)).into_any_element()),
            Kind::Speed => {
                let row = cx.weak_entity();
                let units = Tabs::new(self.speed_unit, move |unit, window, cx| {
                    let _ = row.update(cx, |row, cx| {
                        row.speed_unit = unit;
                        row.commit(&join_speed(split_speed(&row.known).0, unit), window, cx);
                    });
                });
                let units = units.segments().tab(self.id("-kb"), "KB/s", 'K').tab(
                    self.id("-mb"),
                    "MB/s",
                    'M',
                );
                Some(beside(line?.w(px(80.)), units, cx))
            }
            Kind::Port { .. } | Kind::Ports { .. } => {
                let roll = Btn::icon(
                    self.id("-roll"),
                    IconName::Dices,
                    tr("preferences.randomize-port", cx),
                )
                .last()
                .on_click(cx.listener(|row, _, window, cx| row.generate(window, cx)));
                Some(beside(line?.w(px(NARROW)), roll, cx))
            }
            Kind::Secret { can_generate } => {
                let line = wide(line?.mask_toggle());
                if !can_generate {
                    return Some(line.into_any_element());
                }
                let tip = tr("preferences.generate-rpc-secret", cx);
                let roll = Btn::icon(self.id("-roll"), IconName::Dices, tip)
                    .last()
                    .on_click(cx.listener(|row, _, window, cx| row.generate(window, cx)));
                let secret = self.known.clone();
                let tip = tr("preferences.rpc-copy-secret", cx);
                let copy = Btn::icon(self.id("-copy"), IconName::Copy, tip)
                    .disabled(secret.is_empty())
                    .on_click(move |_, window, cx| {
                        copy(secret.clone(), "share.copied", window, cx);
                    });
                Some(beside(beside(line, copy, cx), roll, cx))
            }
            Kind::Path { is_folder, .. } => {
                let browse = Btn::icon(
                    self.id("-browse"),
                    IconName::FolderOpen,
                    tr("app.browse", cx),
                )
                .on_click(cx.listener(move |_, _, window, cx| browse(is_folder, window, cx)));
                if self.setting.key != LOG_FOLDER {
                    return Some(beside(wide(line?), browse.last(), cx));
                }
                let field = beside(wide(line?), browse, cx);
                let tip = tr("health.fixes.open-log-dir", cx);
                let open = Btn::icon(self.id("-open"), IconName::ExternalLink, tip)
                    .last()
                    .on_click(|_, window, cx| open_log_folder(window, cx));
                Some(beside(field, open, cx))
            }
            Kind::Text { .. } | Kind::Url { .. } => Some(wide(line?).into_any_element()),
            Kind::Choice { .. } | Kind::Language => self.choices(window, cx),
            Kind::Lines | Kind::Folders | Kind::Extensions | Kind::Own { .. } => None,
        }
    }

    fn choices(&self, _: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Control::Picker(state) = &self.control {
            let picker = picker(state, cx)
                .id(self.id(""))
                .accessibility_label(tr(self.setting.label, cx));
            return Some(wide(picker).into_any_element());
        }
        let Kind::Choice { options } = self.setting.kind else {
            return None;
        };
        let row = cx.weak_entity();
        let chosen = options.iter().find(|(value, _)| *value == self.known);
        let tabs = Tabs::new(
            chosen.map_or("", |(value, _)| *value),
            move |value, window, cx| {
                let _ = row.update(cx, |row, cx| row.commit(value, window, cx));
            },
        );
        let tabs = options
            .iter()
            .fold(tabs.segments(), |tabs, (value, label)| {
                tabs.tab(self.id(&format!("-{value}")), tr(label, cx), *value)
            });
        Some(div().flex_shrink_0().child(tabs).into_any_element())
    }
}

fn browse(is_folder: bool, window: &mut Window, cx: &mut Context<SettingRow>) {
    let row = cx.weak_entity();
    let what = if is_folder { Pick::Folder } else { Pick::File };
    pick(what, window, cx, move |paths, window, cx| {
        let Some(path) = paths.into_iter().next() else {
            return;
        };
        let _ = row.update(cx, |row, cx| {
            row.commit(&path.to_string_lossy(), window, cx)
        });
    });
}

// Fills the line it has for itself in a narrow window
fn wide(field: impl IntoElement) -> Div {
    div().flex_grow(1.).w(px(WIDE)).min_w_0().child(field)
}

fn beside(field: impl IntoElement, el: impl IntoElement, cx: &Context<SettingRow>) -> AnyElement {
    let row = h_flex().flex_row_dir(cx).flex_grow(1.).gap(gap::BOUND);
    row.child(field).child(el).into_any_element()
}

fn with_unit(
    line: gpui_kit::component::input::Input,
    unit: &str,
    cx: &Context<SettingRow>,
) -> AnyElement {
    let line = line.w(px(NARROW));
    if unit.is_empty() {
        return line.into_any_element();
    }
    let p = Palette::current(cx);
    line.suffix(div().flex_shrink_0().note(&p).child(tr(unit, cx)))
        .into_any_element()
}

// The amount of a speed stands in the field and its unit next to it
fn field_text(kind: Kind, text: &str) -> String {
    if kind != Kind::Speed {
        return text.to_string();
    }
    let (amount, _) = split_speed(text);
    if amount == 0 {
        String::new()
    } else {
        amount.to_string()
    }
}

fn choices_of(setting: &Setting, text: &str, cx: &Context<SettingRow>) -> Vec<Choice<String>> {
    if setting.kind == Kind::Language {
        let named = AVAILABLE_LOCALES.iter();
        let named =
            named.map(|locale| Choice(locale.native_label.to_string(), locale.tag.to_string()));
        let auto = Choice(tr("preferences.theme-auto", cx), "auto".to_string());
        return std::iter::once(auto).chain(named).collect();
    }
    let Kind::Choice { options } = setting.kind else {
        return Vec::new();
    };
    let mut choices: Vec<_> = options
        .iter()
        .map(|(value, label)| Choice(tr(label, cx), (*value).to_string()))
        .collect();
    if !text.is_empty() && !options.iter().any(|(value, _)| *value == text) {
        choices.push(Choice(text.to_string(), text.to_string()));
    }
    choices
}

fn placeholder_of(kind: Kind) -> &'static str {
    if let Kind::Text { placeholder }
    | Kind::Url { placeholder, .. }
    | Kind::Path { placeholder, .. } = kind
    {
        placeholder
    } else if kind == Kind::Speed {
        "∞"
    } else {
        ""
    }
}

fn control_for(
    setting: &'static Setting,
    text: &str,
    window: &mut Window,
    cx: &mut Context<SettingRow>,
) -> (Control, Option<Subscription>) {
    let shown = field_text(setting.kind, text);
    match setting.kind {
        Kind::Switch | Kind::Either { .. } | Kind::Own { .. } => (Control::None, None),
        Kind::Choice { .. } | Kind::Language => {
            let choices = choices_of(setting, text, cx);
            let letters: usize = choices.iter().map(|choice| choice.0.chars().count()).sum();
            let is_offered =
                matches!(setting.kind, Kind::Choice { options } if options.len() == choices.len());
            if is_offered && letters <= MAX_SEGMENT_LETTERS {
                return (Control::None, None);
            }
            let chosen = choices.iter().position(|choice| choice.1 == shown);
            let is_long = choices.len() > 10;
            let state = cx.new(|cx| {
                Choices::new(choices.into(), chosen.map(IndexPath::new), window, cx)
                    .searchable(is_long)
            });
            let changed = cx.subscribe_in(
                &state,
                window,
                |row, _, event: &SelectEvent<Options>, window, cx| {
                    let SelectEvent::Confirm(Some(value)) = event else {
                        return;
                    };
                    row.commit(value, window, cx);
                },
            );
            (Control::Picker(state), Some(changed))
        }
        Kind::Lines | Kind::Folders | Kind::Extensions => {
            let state = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 8)
                    .default_value(shown)
            });
            let changed = cx.subscribe_in(&state, window, |row, _, event, window, cx| {
                if matches!(event, InputEvent::Blur) {
                    row.commit_typed(window, cx);
                }
            });
            (Control::Area(state), Some(changed))
        }
        Kind::Number { .. }
        | Kind::Decimal { .. }
        | Kind::LowestSpeed { .. }
        | Kind::Speed
        | Kind::Port { .. }
        | Kind::Ports { .. }
        | Kind::Text { .. }
        | Kind::Url { .. }
        | Kind::Secret { .. }
        | Kind::Path { .. } => {
            let hint = match setting.key {
                LOG_FOLDER => prefs(cx).text("app-log-path").to_string(),
                _ => tr(placeholder_of(setting.kind), cx),
            };
            let is_secret = matches!(setting.kind, Kind::Secret { .. });
            let state = cx.new(|cx| {
                let state = InputState::new(window, cx)
                    .placeholder(hint)
                    .masked(is_secret);
                state.default_value(shown)
            });
            let changed = cx.subscribe_in(&state, window, |row, _, event, window, cx| {
                if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    row.commit_typed(window, cx);
                }
            });
            (Control::Line(state), Some(changed))
        }
    }
}

impl Render for SettingRow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow(window, cx);
        let mut row = Row::new(tr(self.setting.label, cx));
        if !self.setting.hint.is_empty() {
            let port = [("port", self.known.as_str())];
            row = row.hint(i18n(cx).t_args(self.setting.hint, &port));
        }
        if let Some(control) = self.side_control(window, cx) {
            row = row.control(control);
        }
        if let Control::Area(state) = &self.control {
            row = row.below(code_area(state, cx).w_full());
        }
        match self.problem {
            Some(key) => row.below(problem(tr(key, cx), cx)),
            None => row,
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use serde_json::json;

    use crate::shell::windows;
    use crate::ui::stage::Stage;

    #[gpui_kit::test]
    fn typed_text_is_saved_when_its_field_goes(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({ "slsk-enable": true }), 1100., cx);
        let type_name = |stage: &mut Stage, name: &str| {
            stage.click("nav-preferences");
            stage.click("pref-tab-P2p");
            stage.click("pref-search");
            stage.input("slsk-username");
            stage.click("pref-slsk-username");
            stage.input(name);
        };
        type_name(&mut stage, "left");
        stage.click("pref-tab-Downloads");
        stage.until("name saved by another tab", |stage| {
            stage.setting("slsk-username") == json!("left")
        });
        stage.app(|cx| windows::on_workspace(cx, |view, window, cx| view.close_pages(window, cx)));
        type_name(&mut stage, "quit");
        stage.app(|cx| windows::on_workspace(cx, |view, window, cx| view.close_pages(window, cx)));
        stage.until("name saved by quitting", |stage| {
            let name = stage.setting("slsk-username");
            name.as_str().is_some_and(|name| name.contains("quit"))
        });
    }
}
