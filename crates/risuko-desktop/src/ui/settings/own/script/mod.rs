mod approval;

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    div, px, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, TestSupportExt as _, Window,
};
use risuko_core::engine::policy::{ScriptOutcome, ScriptRules};
use risuko_core::policies::ScriptPair;
use risuko_core::settings::Setting;
use risuko_core::RisukoCore;
use serde_json::{Map, Value};

use self::approval::Wanted;
use crate::ui::kit::{switch, text_field, toast, Btn, Group, Row};
use crate::ui::settings::change;
use crate::ui::shared::{prefs, tr, AskCore as _};
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::system::{pick, Pick};
use crate::ui::theme::{mono_font_family, sp, Palette};

const ENABLED: &str = "completion-script-enabled";
const COMMAND: &str = "completion-script-command";
const ARGS: &str = "completion-script-args";
const TIMEOUT: &str = "completion-script-timeout-ms";
const TIMEOUT_RANGE: (u64, u64) = (1_000, 300_000);
const USUAL_TIMEOUT: u64 = 30_000;

#[derive(Clone, Copy)]
enum Field {
    Command,
    Args,
    Timeout,
}

const FIELDS: [(Field, &str, &str); 3] = [
    (
        Field::Command,
        COMMAND,
        "preferences.completion-script-command-placeholder",
    ),
    (
        Field::Args,
        ARGS,
        "preferences.completion-script-args-placeholder",
    ),
    (Field::Timeout, TIMEOUT, ""),
];

enum Test {
    Idle,
    Running,
    Done(String),
}

pub struct Script {
    setting: &'static Setting,
    lines: [Entity<InputState>; 3],
    // What each field showed when it was last in step with the preference
    known: [String; 3],
    wanted: Option<Wanted>,
    test: Test,
    _typed: [Subscription; 3],
}

fn stored(key: &str, cx: &Context<Script>) -> String {
    let prefs = prefs(cx);
    if key == TIMEOUT {
        let millis = prefs
            .number(key)
            .and_then(|millis| u64::try_from(millis).ok());
        millis.unwrap_or(USUAL_TIMEOUT).to_string()
    } else {
        prefs.text(key).to_string()
    }
}

fn report(outcome: &ScriptOutcome) -> String {
    let code = outcome
        .exit_code
        .map_or_else(|| "n/a".to_string(), |code| code.to_string());
    let mut report = format!(
        "exit={code} duration={}ms timed_out={}",
        outcome.duration_ms, outcome.timed_out
    );
    if let Some(message) = &outcome.message {
        report.push_str(&format!("\nmessage: {message}"));
    }
    for (name, text) in [("stdout", &outcome.stdout), ("stderr", &outcome.stderr)] {
        if !text.is_empty() {
            report.push_str(&format!("\n{name}:\n{text}"));
        }
    }
    report
}

impl Script {
    pub fn new(setting: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let known = FIELDS.map(|(_, key, _)| stored(key, cx));
        let lines = FIELDS.map(|(field, _, hint)| {
            let text = known[field as usize].clone();
            let hint = if hint.is_empty() {
                String::new()
            } else {
                tr(hint, cx)
            };
            cx.new(|cx| {
                let line = InputState::new(window, cx).placeholder(hint);
                line.default_value(text)
            })
        });
        let typed = FIELDS.map(|(field, ..)| {
            let line = &lines[field as usize];
            cx.subscribe_in(line, window, move |view, _, event, window, cx| {
                if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    view.commit(field, window, cx);
                }
            })
        });
        Self {
            setting,
            lines,
            known,
            wanted: None,
            test: Test::Idle,
            _typed: typed,
        }
    }

    fn typed(&self, field: Field, cx: &Context<Self>) -> String {
        self.lines[field as usize].read(cx).value().to_string()
    }

    fn pair(&self, cx: &Context<Self>) -> ScriptPair {
        ScriptPair::new(
            &self.typed(Field::Command, cx),
            &self.typed(Field::Args, cx),
        )
    }

    fn timeout(&self, cx: &Context<Self>) -> u64 {
        let typed = self.typed(Field::Timeout, cx);
        let millis = typed.trim().parse().unwrap_or(USUAL_TIMEOUT);
        millis.clamp(TIMEOUT_RANGE.0, TIMEOUT_RANGE.1)
    }

    fn show(&mut self, field: Field, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.known[field as usize].clone_from(&text);
        self.lines[field as usize].update(cx, |line, cx| line.set_value(text, window, cx));
    }

    // The command and the arguments as typed, where they differ from the saved ones
    fn changed_pair(&self, cx: &Context<Self>) -> Map<String, Value> {
        let pair = self.pair(cx);
        let typed = [(COMMAND, pair.command), (ARGS, pair.args)];
        let typed = typed.into_iter();
        let changed = typed.filter(|(key, text)| *text != stored(key, cx));
        changed
            .map(|(key, text)| (key.to_string(), text.into()))
            .collect()
    }

    fn commit(&mut self, field: Field, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(field, Field::Timeout) {
            let millis = self.timeout(cx);
            self.show(field, millis.to_string(), window, cx);
            if millis.to_string() != stored(TIMEOUT, cx) {
                save(Map::from_iter([(TIMEOUT.to_string(), millis.into())]), cx);
            }
            return;
        }
        let patch = self.changed_pair(cx);
        if patch.is_empty() {
            return;
        }
        let pair = self.pair(cx);
        if prefs(cx).on(ENABLED) && !pair.command.is_empty() {
            self.request(pair, patch, None, window, cx);
        } else {
            save(patch, cx);
        }
    }

    fn turn(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut patch = self.changed_pair(cx);
        patch.insert(ENABLED.to_string(), on.into());
        let pair = self.pair(cx);
        if on && !pair.command.is_empty() {
            self.request(pair, patch, None, window, cx);
        } else {
            self.wanted = None;
            save(patch, cx);
        }
    }

    fn test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pair = self.pair(cx);
        if pair.command.is_empty() {
            let empty = tr("preferences.completion-script-empty", cx);
            return toast::error(empty, window, cx);
        }
        let rules = ScriptRules {
            enabled: true,
            command: pair.command.clone(),
            args: pair.args.clone(),
            timeout: Duration::from_millis(self.timeout(cx)),
        };
        self.request(pair, Map::new(), Some(rules), window, cx);
    }

    fn run(&mut self, rules: ScriptRules, window: &mut Window, cx: &mut Context<Self>) {
        self.test = Test::Running;
        cx.notify();
        let work = async move |core: Arc<RisukoCore>| core.policies.scripts.test(&rules).await;
        cx.ask(window, work, |view, outcome, window, cx| {
            if outcome.success {
                let done = tr("preferences.completion-script-test-ok", cx);
                toast::success(done, window, cx);
            } else {
                let failed = tr("preferences.completion-script-test-fail", cx);
                toast::error(failed, window, cx);
            }
            view.test = Test::Done(report(&outcome));
            cx.notify();
        });
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        pick(Pick::File, window, cx, move |paths, window, cx| {
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = view.update(cx, |view, cx| {
                let path = path.to_string_lossy().into_owned();
                view.lines[Field::Command as usize]
                    .update(cx, |line, cx| line.set_value(path, window, cx));
                view.commit(Field::Command, window, cx);
            });
        });
    }

    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.wanted.is_some() {
            return;
        }
        for (field, key, _) in FIELDS {
            let saved = stored(key, cx);
            let line = &self.lines[field as usize];
            if saved != self.known[field as usize] && !line.focus_handle(cx).is_focused(window) {
                self.show(field, saved, window, cx);
            }
        }
    }

    fn field(&self, field: Field, id: &'static str, cx: &Context<Self>) -> impl IntoElement {
        let line = &self.lines[field as usize];
        text_field(line, cx).id(id)
    }

    fn fields(&self, cx: &mut Context<Self>) -> [Row; 4] {
        let browse = Btn::icon(
            "pref-completion-script-command-browse",
            IconName::FolderOpen,
            tr("app.browse", cx),
        )
        .last()
        .on_click(cx.listener(|view, _, window, cx| view.browse(window, cx)));
        let command = h_flex()
            .flex_row_dir(cx)
            .gap(gap::BOUND)
            .child(div().flex_1().min_w_0().child(self.field(
                Field::Command,
                "pref-completion-script-command",
                cx,
            )))
            .child(browse);
        let args = self.field(Field::Args, "pref-completion-script-args", cx);
        let timeout = div().w(px(128.)).flex_shrink_0().child(self.field(
            Field::Timeout,
            "pref-completion-script-timeout-ms",
            cx,
        ));
        let test = Btn::new("script-test", tr("preferences.completion-script-test", cx))
            .busy(matches!(self.test, Test::Running))
            .on_click(cx.listener(|view, _, window, cx| view.test(window, cx)));
        let mut tested = Row::new("").control(test);
        if let Test::Done(report) = &self.test {
            tested = tested.below(output(report.clone().into(), cx));
        }
        [
            Row::new(tr("preferences.completion-script-command", cx)).below(command),
            Row::new(tr("preferences.completion-script-args", cx))
                .hint(tr("preferences.completion-script-args-tips", cx))
                .below(args),
            Row::new(tr("preferences.completion-script-timeout", cx)).control(timeout),
            tested,
        ]
    }
}

fn save(patch: Map<String, Value>, cx: &mut Context<Script>) {
    cx.defer(move |cx| change(patch, cx));
}

fn output(report: SharedString, cx: &Context<Script>) -> impl IntoElement {
    let p = Palette::current(cx);
    div()
        .id("script-output")
        .max_h(px(160.))
        .overflow_y_scroll()
        .p(inset::WELL)
        .rounded(radius::CONTROL)
        .bg(p.fill)
        .font_family(mono_font_family())
        .text_size(sp(12.))
        .text_color(p.text_1)
        .child(report)
        .test_support()
}

impl Render for Script {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow(window, cx);
        let is_on = prefs(cx).on(ENABLED);
        let label = tr(self.setting.label, cx);
        let view = cx.weak_entity();
        let toggle = switch(
            "pref-completion-script-enabled",
            is_on,
            label.clone(),
            move |on, window, cx| {
                let _ = view.update(cx, |view, cx| view.turn(on, window, cx));
            },
        );
        let group = Group::new().child(Row::new(label).control(toggle));
        if is_on {
            group.under(self.fields(cx))
        } else {
            group
        }
    }
}

#[cfg(test)]
mod tests;
