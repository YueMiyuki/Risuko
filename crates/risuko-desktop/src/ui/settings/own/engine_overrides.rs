use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::{
    AppContext as _, Context, Entity, IntoElement, Render, Styled as _, Subscription, Window,
};
use risuko_core::preferences::parse_and_validate_engine_overrides;
use risuko_core::settings::Setting;
use serde_json::Value;

use crate::ui::kit::{code_area, problem, toast, Row};
use crate::ui::settings::change_one;
use crate::ui::shared::{i18n, prefs, tr};

const LINES: usize = 6;

pub struct EngineOverrides {
    setting: &'static Setting,
    field: Entity<TextareaState>,
    known: String,
    problem: Option<&'static str>,
    _typed: Subscription,
}

fn stored(setting: &Setting, cx: &Context<EngineOverrides>) -> String {
    match prefs(cx).get(setting.key) {
        Some(Value::Object(options)) if !options.is_empty() => {
            serde_json::to_string_pretty(options).unwrap_or_default()
        }
        _ => String::new(),
    }
}

impl EngineOverrides {
    pub fn new(setting: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let known = stored(setting, cx);
        let hint = tr("preferences.engine-overrides-placeholder", cx);
        let field = cx.new(|cx| {
            let field = TextareaState::new(window, cx).rows(LINES).placeholder(hint);
            field.default_value(known.clone())
        });
        let typed = cx.subscribe_in(&field, window, |view, _, event, window, cx| {
            if matches!(event, InputEvent::Blur) {
                view.commit(window, cx);
            }
        });
        Self {
            setting,
            field,
            known,
            problem: None,
            _typed: typed,
        }
    }

    fn commit(&mut self, window: &Window, cx: &mut Context<Self>) {
        let typed = self.field.read(cx).value().to_string();
        self.problem = None;
        if typed != self.known {
            match parse_and_validate_engine_overrides(&typed) {
                Ok((options, dropped)) => {
                    if !dropped.is_empty() {
                        let keys = dropped.join(", ");
                        let key = "preferences.engine-overrides-reserved-keys";
                        toast::warning(i18n(cx).t_args(key, &[("keys", &keys)]), window, cx);
                    }
                    self.known = typed;
                    let key = self.setting.key;
                    cx.defer(move |cx| change_one(key, options, cx));
                }
                Err(key) => self.problem = Some(key),
            }
        }
        cx.notify();
    }
}

impl Render for EngineOverrides {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = code_area(&self.field, cx).w_full();
        let row = Row::new(tr(self.setting.label, cx))
            .hint(tr(self.setting.hint, cx))
            .below(field);
        match self.problem {
            Some(key) => row.below(problem(tr(key, cx), cx)),
            None => row,
        }
    }
}
