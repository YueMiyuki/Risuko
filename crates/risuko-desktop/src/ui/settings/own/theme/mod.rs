mod editor;
pub(in crate::ui::settings::own) mod preview;
#[cfg(test)]
mod tests;

use std::time::Duration;

use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    App, Context, IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription,
    Task, Window,
};
use risuko_core::settings::Setting;
use risuko_core::theme::{
    ActiveColorScheme, BuiltInColorScheme, ColorRole, DarkColorScheme, LightColorScheme,
    SchemeName, SchemePolarity, CUSTOM_SCHEME_ID,
};
use serde_json::{Map, Value};

use self::editor::Editor;
use self::preview::{tile, window_of};
use crate::shell::follow_prefs;
use crate::ui::kit::{Group, Row};
use crate::ui::settings::change;
use crate::ui::shared::{prefs, show_unsaved, tr};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::Palette;

const PAUSE: Duration = Duration::from_millis(400);
const MODE: (f32, f32) = (96., 60.);
const SCHEME: (f32, f32) = (84., 52.);

// Colors shown on screen and not saved yet
#[derive(Default)]
struct Pending {
    patch: Map<String, Value>,
    timer: Option<Task<()>>,
}

pub struct Theme {
    setting: &'static Setting,
    light: Option<Editor>,
    dark: Option<Editor>,
    pending: Pending,
    _left: Subscription,
}

fn label_of(name: SchemeName, cx: &App) -> String {
    match name {
        SchemeName::Proper(name) => name.to_string(),
        SchemeName::Localized(key) => tr(key, cx),
    }
}

fn built_ins(polarity: SchemePolarity) -> Vec<BuiltInColorScheme> {
    match polarity {
        SchemePolarity::Light => LightColorScheme::ALL
            .map(BuiltInColorScheme::Light)
            .to_vec(),
        SchemePolarity::Dark => DarkColorScheme::ALL.map(BuiltInColorScheme::Dark).to_vec(),
    }
}

const fn prefix_of(polarity: SchemePolarity) -> &'static str {
    match polarity {
        SchemePolarity::Light => "theme-light",
        SchemePolarity::Dark => "theme-dark",
    }
}

fn save(patch: Map<String, Value>, cx: &mut Context<Theme>) {
    cx.defer(move |cx| change(patch, cx));
}

impl Theme {
    pub fn new(setting: &'static Setting, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let left = cx.on_release(|theme, cx| {
            let unsaved = std::mem::take(&mut theme.pending.patch);
            if !unsaved.is_empty() {
                cx.defer(move |cx| change(unsaved, cx));
            }
        });
        Self {
            setting,
            light: None,
            dark: None,
            pending: Pending::default(),
            _left: left,
        }
    }

    fn preview(
        &mut self,
        polarity: SchemePolarity,
        role: ColorRole,
        color: u32,
        cx: &mut Context<Self>,
    ) {
        let prefs = prefs(cx);
        if polarity.custom_from_config(prefs.all()).colors().get(role) == color {
            return;
        }
        let key = polarity.custom_key();
        let value = polarity.recolored_custom(prefs.all(), role, color);
        self.pending.patch.insert(key.to_string(), value.clone());
        let shown = Map::from_iter([(key.to_string(), value)]);
        follow_prefs(|cx| show_unsaved(&shown, cx), cx);
        self.pending.timer = Some(cx.spawn(async move |theme, cx| {
            cx.background_executor().timer(PAUSE).await;
            let _ = theme.update(cx, |theme, cx| {
                save(std::mem::take(&mut theme.pending.patch), cx);
            });
        }));
        cx.notify();
    }

    fn reset(&mut self, polarity: SchemePolarity, cx: &mut Context<Self>) {
        let key = polarity.custom_key();
        self.pending.patch.remove(key);
        let custom = polarity.custom_from_config(prefs(cx).all());
        save(
            Map::from_iter([(key.to_string(), custom.reset().to_value())]),
            cx,
        );
    }

    fn delete(&mut self, polarity: SchemePolarity, cx: &mut Context<Self>) {
        let key = polarity.custom_key();
        self.pending.patch.remove(key);
        let base = polarity.custom_from_config(prefs(cx).all()).base();
        let patch = [
            (polarity.select_key().to_string(), Value::from(base.id())),
            (key.to_string(), Value::Null),
        ];
        save(Map::from_iter(patch), cx);
    }

    // The first time, custom starts as a copy of the scheme in use
    fn select_custom(polarity: SchemePolarity, cx: &mut Context<Self>) {
        let prefs = prefs(cx);
        let mut patch = Map::from_iter([(
            polarity.select_key().to_string(),
            Value::from(CUSTOM_SCHEME_ID),
        )]);
        if !polarity.has_saved_custom(prefs.all()) {
            let copy = polarity.custom_from_config(prefs.all()).to_value();
            patch.insert(polarity.custom_key().to_string(), copy);
        }
        save(patch, cx);
    }

    fn modes(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let prefs = prefs(cx);
        let mode = self.setting.text(prefs.all());
        let [light, dark] = [SchemePolarity::Light, SchemePolarity::Dark]
            .map(|polarity| Palette::from_scheme(polarity.active_from_config(prefs.all())));
        let choices = [
            ("auto", "preferences.theme-auto"),
            ("light", "preferences.theme-light"),
            ("dark", "preferences.theme-dark"),
        ];
        let tiles = choices.map(|(value, label)| {
            let (width, height) = MODE;
            let picture = h_flex().flex_row_dir(cx);
            let picture = match value {
                "light" => picture.child(window_of(&light, width, height, cx)),
                "dark" => picture.child(window_of(&dark, width, height, cx)),
                _ => picture
                    .child(window_of(&light, width / 2., height, cx))
                    .child(window_of(&dark, width / 2., height, cx)),
            };
            let key = self.setting.key;
            let choose = cx.listener(move |_, _, _, cx| {
                save(Map::from_iter([(key.to_string(), value.into())]), cx);
            });
            let id = SharedString::from(format!("theme-{value}"));
            tile(id, tr(label, cx), mode == value, width, picture, choose, cx)
        });
        h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .px(inset::WELL)
            .py(inset::WELL)
            .gap(gap::SECTION)
            .children(tiles)
    }

    fn schemes(
        &mut self,
        polarity: SchemePolarity,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let prefs = prefs(cx);
        let current = polarity.active_from_config(prefs.all());
        let prefix = prefix_of(polarity);
        let (width, height) = SCHEME;
        let mut tiles = Vec::new();
        for scheme in built_ins(polarity) {
            let palette = Palette::from_scheme(scheme.into());
            let picture = window_of(&palette, width, height, cx);
            let choose = cx.listener(move |_, _, _, cx| {
                let patch = (polarity.select_key().to_string(), Value::from(scheme.id()));
                save(Map::from_iter([patch]), cx);
            });
            let id = SharedString::from(format!("{prefix}-{}", scheme.id()));
            let is_on = current == ActiveColorScheme::from(scheme);
            let label = label_of(scheme.name(), cx);
            tiles.push(tile(id, label, is_on, width, picture, choose, cx).into_any_element());
        }
        let custom = polarity.custom_from_config(prefs.all());
        let palette = Palette::from_scheme(ActiveColorScheme::Custom(custom));
        let is_custom = matches!(current, ActiveColorScheme::Custom(_));
        let picture = window_of(&palette, width, height, cx);
        let choose = cx.listener(move |_, _, _, cx| Self::select_custom(polarity, cx));
        let id = SharedString::from(format!("{prefix}-{CUSTOM_SCHEME_ID}"));
        let label = tr("preferences.color-scheme-custom", cx);
        tiles.push(tile(id, label, is_custom, width, picture, choose, cx).into_any_element());

        let title = match polarity {
            SchemePolarity::Light => "preferences.color-scheme-light",
            SchemePolarity::Dark => "preferences.color-scheme-dark",
        };
        let grid = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .items_start()
            .gap(gap::PEER)
            .children(tiles);
        let mut body = v_flex().w_full().gap(gap::GROUP).child(grid);
        if is_custom {
            let slot = match polarity {
                SchemePolarity::Light => &mut self.light,
                SchemePolarity::Dark => &mut self.dark,
            };
            let editor = slot.get_or_insert_with(|| Editor::new(polarity, window, cx));
            body = body.child(editor.render(polarity, prefix, custom, window, cx));
        }
        Row::new(tr(title, cx)).below(body)
    }
}

impl Render for Theme {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.setting.text(prefs(cx).all());
        let mut group = Group::new().child(self.modes(cx));
        if mode != "dark" {
            group = group.child(self.schemes(SchemePolarity::Light, window, cx));
        }
        if mode != "light" {
            group = group.child(self.schemes(SchemePolarity::Dark, window, cx));
        }
        group
    }
}
