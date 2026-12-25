use gpui_kit::TestAppContext;
use serde_json::json;

use super::*;
use crate::shell::Command;
use crate::ui::kit::toast::Kind;
use crate::ui::stage::Stage;

fn program(stage: &Stage) -> String {
    let program = stage.dir().join("after.sh");
    std::fs::write(&program, "#!/bin/sh\n").expect("script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(&program, mode).expect("executable");
    }
    program.to_string_lossy().into_owned()
}

#[gpui_kit::test]
fn a_command_left_for_another_tab_is_still_asked_about(cx: &mut TestAppContext) {
    let mut stage = Stage::new(&json!({ "completion-script-enabled": true }), 1024., cx);
    let program = program(&stage);
    stage.app(|cx| Command::FindSetting("completion script".to_string()).send(cx));

    stage.click("pref-completion-script-command");
    stage.input(&program);
    stage.click("pref-tab-General");
    stage.click("script-approve-yes");
    stage.until("the command to be saved", |stage| {
        stage.draw(|_, _| {});
        stage.setting(COMMAND) == json!(program)
    });
}

#[gpui_kit::test]
fn a_changed_script_is_saved_only_after_it_was_allowed(cx: &mut TestAppContext) {
    let mut stage = Stage::new(&json!({ "completion-script-enabled": true }), 1024., cx);
    let program = program(&stage);
    stage.app(|cx| Command::FindSetting("completion script".to_string()).send(cx));

    stage.click("pref-completion-script-command");
    stage.input(&program);
    stage.press("enter");
    stage.click("script-approve-no");
    assert_eq!(stage.setting(COMMAND).as_str().unwrap_or_default(), "");

    stage.click("pref-completion-script-command");
    stage.input(&program);
    stage.press("enter");
    stage.click("script-approve-yes");
    stage.until("the command to be saved", |stage| {
        stage.draw(|_, _| {});
        stage.setting(COMMAND) == json!(program)
    });
    let is_approved = stage.core.runtime_handle().block_on(
        stage
            .core
            .policies
            .scripts
            .is_approved(&ScriptPair::new(&program, "")),
    );
    assert!(is_approved);

    // A command that cannot be approved is put back, and the next one is asked about
    stage.click("pref-completion-script-args");
    stage.input(&"x".repeat(700));
    stage.press("enter");
    stage.click("script-approve-yes");
    stage.until("the arguments to be put back", |stage| {
        stage
            .last_toast()
            .is_some_and(|(kind, _)| kind == Kind::Error)
    });
    assert_eq!(stage.setting(ARGS).as_str().unwrap_or_default(), "");
    stage.click("pref-completion-script-args");
    stage.input("--done");
    stage.press("enter");
    stage.wait_for("script-approve-yes");
}
