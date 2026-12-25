use gpui_kit::base::IndexPath;
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::{
    div, px, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, Window,
};
use risuko_core::settings::Setting;

use crate::ui::kit::{picker, Choice, Row};
use crate::ui::settings::change_one;
use crate::ui::shared::{prefs, tr};

const WIDTH: f32 = 260.;
const BUILT_IN: [(&str, &str); 4] = [
    ("system", "preferences.font-family-system"),
    ("rounded", "preferences.font-family-rounded"),
    ("serif", "preferences.font-family-serif"),
    ("mono", "preferences.font-family-mono"),
];

type Fonts = SelectState<SearchableVec<Choice<String>>>;

pub struct Font {
    setting: &'static Setting,
    select: Entity<Fonts>,
    shown: String,
    // Listing the installed fonts takes time, so it waits until the picker is used
    is_listed: bool,
    _watched: [Subscription; 2],
}

fn chosen(setting: &Setting, cx: &Context<Font>) -> String {
    let family = prefs(cx).text(setting.key).trim().to_string();
    if family.is_empty() {
        "system".to_string()
    } else {
        family
    }
}

fn choices(installed: Vec<String>, current: &str, cx: &Context<Font>) -> Vec<Choice<String>> {
    let mut choices: Vec<_> = BUILT_IN
        .iter()
        .map(|(value, label)| Choice(tr(label, cx), (*value).to_string()))
        .collect();
    let is_listed = |name: &str| installed.iter().any(|other| other == name);
    let is_built_in = BUILT_IN.iter().any(|(value, _)| *value == current);
    if !is_built_in && !is_listed(current) {
        choices.push(Choice(current.to_string(), current.to_string()));
    }
    let families = installed.into_iter().filter(|name| !name.starts_with('.'));
    choices.extend(families.map(|name| Choice(name.clone(), name)));
    choices
}

fn index_of(choices: &[Choice<String>], value: &str) -> Option<IndexPath> {
    let index = choices.iter().position(|choice| choice.1 == value);
    index.map(IndexPath::new)
}

impl Font {
    pub fn new(setting: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let shown = chosen(setting, cx);
        let items = choices(Vec::new(), &shown, cx);
        let index = index_of(&items, &shown);
        let select =
            cx.new(|cx| Fonts::new(SearchableVec::new(items), index, window, cx).searchable(true));
        let picked = cx.subscribe(&select, |font, _, event, cx| {
            if let SelectEvent::Confirm(Some(family)) = event {
                let (key, family) = (font.setting.key, family.clone());
                font.shown.clone_from(&family);
                cx.defer(move |cx| change_one(key, family, cx));
            }
        });
        let focus = select.focus_handle(cx);
        let opened = cx.on_focus_in(&focus, window, |font, window, cx| font.list(window, cx));
        Self {
            setting,
            select,
            shown,
            is_listed: false,
            _watched: [picked, opened],
        }
    }

    fn list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.is_listed, true) {
            return;
        }
        let text = cx.text_system().clone();
        let installed = cx
            .background_executor()
            .spawn(async move { text.all_font_names() });
        cx.spawn_in(window, async move |font, cx| {
            let installed = installed.await;
            let _ = font.update_in(cx, |font, window, cx| {
                let items = choices(installed, &font.shown, cx);
                let shown = font.shown.clone();
                font.select.update(cx, |select, cx| {
                    select.set_items(SearchableVec::new(items), window, cx);
                    select.set_selected_value(&shown, window, cx);
                });
            });
        })
        .detach();
    }
}

impl Render for Font {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let family = chosen(self.setting, cx);
        if family != self.shown {
            self.shown = family.clone();
            self.select.update(cx, |select, cx| {
                select.set_selected_value(&family, window, cx);
            });
        }
        let label = tr(self.setting.label, cx);
        let select = picker(&self.select, cx)
            .id("pref-font-family")
            .accessibility_label(label.clone());
        Row::new(label).control(div().flex_shrink_0().w(px(WIDTH)).child(select))
    }
}
