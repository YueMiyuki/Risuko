use gpui_kit::TestAppContext;
use serde_json::json;

use super::*;
use crate::ui::stage::Stage;

#[test]
fn a_pasted_header_line_is_reduced_to_its_cookies() {
    assert_eq!(cookie_header(" Cookie: a=1; b=2 \n"), "a=1; b=2");
    assert_eq!(cookie_header("a=1;\nb=x:y"), "a=1; b=x:y");
    assert_eq!(cookie_header("cookie:"), "");
}

#[gpui_kit::test]
fn pasted_cookies_start_the_download_again(cx: &mut TestAppContext) {
    let mut stage = Stage::new(&json!({}), 1000., cx);
    let gid = stage.add_paused(&["file.zip"]).remove(0);
    let challenge = Challenge {
        gid,
        name: "file.zip".into(),
        host: "127.0.0.1".into(),
        url: "http://127.0.0.1:9/file.zip".into(),
        was_retried: false,
    };
    stage.draw(|window, cx| open(challenge, window, cx));
    // The browsers are only listed, none of their cookies are read here
    stage.click("cf-from-paste");
    stage.wait_for("cf-retry");
    stage.draw(|window, cx| {
        let dialog = modal::raise::<Cloudflare>(window, cx).expect("dialog");
        dialog.update(cx, |dialog, cx| {
            dialog
                .pasted
                .update(cx, |line, cx| line.set_value("cf_clearance=1", window, cx));
            dialog.set_agent("Test/1".into(), window, cx);
        });
    });
    stage.click("cf-retry");
    stage.until("closed", |stage| {
        !stage.draw(|window, cx| modal::is_open(window, cx))
    });
}
