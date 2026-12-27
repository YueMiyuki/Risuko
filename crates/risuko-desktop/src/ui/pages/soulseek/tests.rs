use gpui_kit::TestAppContext;
use serde_json::{json, Value};

use crate::ui::kit::toast;
use crate::ui::stage::Stage;

#[gpui_kit::test]
fn a_switched_off_page_offers_the_setting(cx: &mut TestAppContext) {
    let mut stage = Stage::new(&json!({ "slsk-enable": false }), 1024., cx);

    stage.click("nav-soulseek");
    stage.wait_for("slsk-settings");

    assert!(stage.find("slsk-tab-search").is_none());
}

fn sign_up(stage: &Stage, mut account: Value) {
    // The file is read before the keychain, which a test must not reach
    let config = stage.dir().join("config");
    std::fs::create_dir_all(&config).expect("config folder");
    let password = config.join("slsk-credentials.json");
    std::fs::write(password, r#"{"password":"pw"}"#).expect("password");
    account["slsk-enable"] = json!(true);
    account["slsk-username"] = json!("somebody");
    account["slsk-server"] = json!("127.0.0.1:1");
    let core = stage.core.clone();
    core.runtime_handle()
        .block_on(core.save_preference(account, true))
        .expect("saved");
}

#[gpui_kit::test]
fn a_new_file_is_shared_after_another_scan(cx: &mut TestAppContext) {
    let mut stage = Stage::new(&json!({}), 1024., cx);
    let shared = stage.dir().join("shared");
    std::fs::create_dir_all(&shared).expect("shared folder");
    std::fs::write(shared.join("one.mp3"), "1").expect("a file");
    let folders = json!([shared.to_string_lossy()]);
    let sharing = json!({ "slsk-share-enable": true, "slsk-share-dirs": folders });
    sign_up(&stage, sharing);

    stage.click("nav-soulseek");
    stage.wait_for("slsk-rescan");
    std::fs::write(shared.join("two.mp3"), "2").expect("another file");
    stage.click("slsk-rescan");
    stage.until("both files", |stage| {
        let toast = stage.last_toast();
        toast.is_some_and(|(kind, text)| kind == toast::Kind::Success && text.contains('2'))
    });
}

#[gpui_kit::test]
fn a_server_that_is_not_there_is_reported(cx: &mut TestAppContext) {
    let mut stage = Stage::new(&json!({}), 1024., cx);
    sign_up(&stage, json!({}));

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
