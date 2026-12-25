use std::time::Duration;

use gpui_kit::{AppContext as _, TestAppContext};
use risuko_core::settings::Setting;
use risuko_core::theme::{ColorRole, SchemePolarity};
use serde_json::{json, Value};

use super::Theme;
use crate::shell::Command;
use crate::ui::shared::prefs;
use crate::ui::stage::Stage;

const CUSTOM: &str = "color-scheme-custom-dark";

#[gpui_kit::test]
fn a_custom_scheme_copies_the_one_in_use_and_can_be_deleted(cx: &mut TestAppContext) {
    let mut stage = Stage::new(&json!({ "theme": "auto" }), 1024., cx);
    stage.app(|cx| Command::FindSetting("color scheme".to_string()).send(cx));

    stage.click("theme-dark");
    stage.click("theme-dark-nord");
    stage.click("theme-dark-custom");
    stage.wait_for("theme-dark-color-accent");
    stage.until("the copy to be saved", |stage| {
        stage.setting(CUSTOM)["base"] == json!("nord")
    });

    stage.click("theme-dark-delete");
    stage.until("the scheme to be gone", |stage| {
        stage.setting("color-scheme-dark") == json!("nord") && !stage.setting(CUSTOM).is_object()
    });
}

#[gpui_kit::test]
fn a_color_shows_at_once_and_is_saved_after_a_pause_or_on_leaving(cx: &mut TestAppContext) {
    let mut stage = Stage::new(&json!({}), 1024., cx);
    let setting = Setting::find("theme").expect("setting");
    let shown = |stage: &mut Stage| -> Value {
        stage.app(|cx| prefs(cx).get(CUSTOM).cloned().unwrap_or_default())
    };
    let paint = |stage: &mut Stage, color: u32| {
        stage.draw(|window, cx| {
            let theme = cx.new(|cx| Theme::new(setting, window, cx));
            theme.update(cx, |theme, cx| {
                theme.preview(SchemePolarity::Dark, ColorRole::Accent, color, cx);
            });
            theme
        })
    };

    let kept = paint(&mut stage, 0x44_55_66);
    assert_eq!(shown(&mut stage)["accent"], json!("#445566"));
    assert_eq!(stage.setting(CUSTOM), Value::Null);
    stage
        .app(|cx| cx.background_executor().clone())
        .advance_clock(Duration::from_secs(1));
    stage.until("the color to be saved", |stage| {
        stage.draw(|_, _| {});
        stage.setting(CUSTOM)["accent"] == json!("#445566")
    });
    drop(kept);

    drop(paint(&mut stage, 0x11_22_33));
    stage.until("the color left behind to be saved", |stage| {
        stage.draw(|_, _| {});
        stage.setting(CUSTOM)["accent"] == json!("#112233")
    });
}
