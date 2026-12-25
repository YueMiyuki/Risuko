use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Window,
};
use risuko_core::preferences::UA_PRESETS;
use risuko_core::settings::Setting;

use crate::ui::kit::{text_field, Btn, Row};
use crate::ui::settings::change_one;
use crate::ui::shared::{prefs, tr};
use crate::ui::spacing::gap;

pub struct UserAgent {
    setting: &'static Setting,
    line: Entity<InputState>,
    known: String,
    _typed: Subscription,
}

fn preset_name(id: &str) -> &str {
    match id {
        "aria2" => "Aria2",
        "transmission" => "Transmission",
        "chrome" => "Chrome",
        "firefox" => "Firefox",
        other => other,
    }
}

impl UserAgent {
    pub fn new(setting: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let known = prefs(cx).text(setting.key).to_string();
        let line = cx.new(|cx| InputState::new(window, cx).default_value(known.clone()));
        let typed = cx.subscribe(&line, |view, line, event, cx| {
            if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                let typed = line.read(cx).value().trim().to_string();
                view.save(typed, cx);
            }
        });
        Self {
            setting,
            line,
            known,
            _typed: typed,
        }
    }

    fn save(&mut self, agent: String, cx: &mut Context<Self>) {
        if agent == self.known {
            return;
        }
        self.known.clone_from(&agent);
        let key = self.setting.key;
        cx.defer(move |cx| change_one(key, agent, cx));
    }

    fn use_preset(&mut self, agent: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.line
            .update(cx, |line, cx| line.set_value(agent.to_string(), window, cx));
        self.save(agent.to_string(), cx);
    }
}

impl Render for UserAgent {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let stored = prefs(cx).text(self.setting.key).to_string();
        if stored != self.known && !self.line.focus_handle(cx).is_focused(window) {
            self.line
                .update(cx, |line, cx| line.set_value(stored.clone(), window, cx));
            self.known = stored;
        }
        let presets = UA_PRESETS.iter().map(|&(id, agent)| {
            let button = SharedString::from(format!("user-agent-{id}"));
            Btn::new(button, preset_name(id).to_string())
                .small()
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.use_preset(agent, window, cx);
                }))
        });
        let presets: Vec<_> = presets.collect();
        let label = tr(self.setting.label, cx);
        let field = text_field(&self.line, cx)
            .id("pref-user-agent")
            .aria_label(label.clone());
        Row::new(label).below(field).below(
            h_flex()
                .flex_row_dir(cx)
                .flex_wrap()
                .gap(gap::PEER)
                .children(presets),
        )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use serde_json::json;

    use crate::shell::Command;
    use crate::ui::stage::Stage;

    #[gpui_kit::test]
    fn a_typed_value_is_kept_when_another_tab_is_clicked(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({ "user-agent": "before" }), 1024., cx);
        stage.app(|cx| Command::FindSetting("user agent".to_string()).send(cx));
        stage.click("pref-user-agent");
        stage.input(" after");
        stage.click("pref-tab-General");
        stage.until("the user agent to be saved", |stage| {
            stage.draw(|_, _| {});
            let saved = stage.setting("user-agent");
            saved.as_str().is_some_and(|agent| agent.contains("after"))
        });
    }
}
