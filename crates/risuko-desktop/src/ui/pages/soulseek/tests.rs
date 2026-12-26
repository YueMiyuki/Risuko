use gpui_kit::TestAppContext;
use serde_json::json;

use crate::ui::kit::toast;
use crate::ui::stage::Stage;

#[gpui_kit::test]
fn a_switched_off_page_offers_the_setting(cx: &mut TestAppContext) {
    let mut stage = Stage::new(&json!({ "slsk-enable": false }), 1024., cx);

    stage.click("nav-soulseek");
    stage.wait_for("slsk-settings");

    assert!(stage.find("slsk-tab-search").is_none());
}

#[gpui_kit::test]
fn a_server_that_is_not_there_is_reported(cx: &mut TestAppContext) {
    let mut stage = Stage::new(&json!({}), 1024., cx);
    // The file is read before the keychain, which a test must not reach
    let config = stage.dir().join("config");
    std::fs::create_dir_all(&config).expect("config folder");
    let password = config.join("slsk-credentials.json");
    std::fs::write(password, r#"{"password":"pw"}"#).expect("password");
    let account = json!({
        "slsk-enable": true,
        "slsk-username": "somebody",
        "slsk-server": "127.0.0.1:1",
    });
    let core = stage.core.clone();
    core.runtime_handle()
        .block_on(core.save_preference(account, true))
        .expect("saved");

    stage.click("nav-soulseek");
    stage.click("slsk-tab-library");
    stage.wait_for("slsk-browse-btn");
    stage.click("slsk-tab-search");
    stage.click("slsk-query");
    stage.input("jazz");
    stage.click("slsk-search-btn");
    stage.until("the error", |stage| {
        matches!(stage.last_toast(), Some((toast::Kind::Error, _)))
    });
}
