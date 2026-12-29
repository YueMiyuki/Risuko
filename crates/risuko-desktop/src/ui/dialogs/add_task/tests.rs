use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{point, px, ScrollDelta, TestAppContext};
use risuko_core::tasks::TaskQuery;
use serde_json::{json, Map, Value};

use super::Seed;
use crate::ui::stage::Stage;

fn links(stage: &mut Stage) -> Vec<String> {
    let query = TaskQuery::default();
    let asked = stage.core.list_tasks(&query);
    let list = stage.core.runtime_handle().block_on(asked).expect("list");
    let tasks = list.tasks.iter();
    tasks.map(|task| task.name.clone()).collect()
}

fn to_the_end(stage: &mut Stage) {
    stage.wait_for("add-task-scroll");
    stage.draw(|window, cx| {
        let down = ScrollDelta::Pixels(point(px(0.), px(-4000.)));
        window.scroll("add-task-scroll", down, cx);
    });
}

#[gpui_kit::test]
fn a_typed_link_is_added_with_enter(cx: &mut TestAppContext) {
    let mut stage = Stage::new(&json!({}), 1024., cx);
    stage.draw(|window, cx| super::open(Seed::default(), window, cx));
    stage.wait_for("add-task-urls");
    stage.input("http://127.0.0.1:9/one.bin");
    stage.press("enter");
    stage.until("the dialog to close", |stage| {
        stage.find("add-task-dialog").is_none()
    });
    assert_eq!(links(&mut stage).len(), 1);
}

#[gpui_kit::test]
fn what_cannot_be_added_stays_with_its_reason(cx: &mut TestAppContext) {
    let mut stage = Stage::new(&json!({}), 1024., cx);
    let seed = Seed {
        links: vec!["http://127.0.0.1:9/good.bin\nwhat://is.this".to_string()],
        options: Map::from_iter([("pause".to_string(), Value::from("true"))]),
        ..Seed::default()
    };
    stage.draw(|window, cx| super::open(seed, window, cx));
    stage.click("add-submit-btn");
    // Other notices can follow the answer, so the rows are what tells
    stage.until("the answer", |stage| stage.find("add-rm-item-1").is_none());
    assert!(stage.find("add-rm-item-0").is_some());
    assert_eq!(links(&mut stage).len(), 1);
}

#[gpui_kit::test]
fn a_pasted_link_becomes_a_row(cx: &mut TestAppContext) {
    let mut stage = Stage::new(&json!({}), 1024., cx);
    stage.draw(|window, cx| super::open(Seed::default(), window, cx));
    stage.wait_for("add-task-urls");
    let link = gpui_kit::ClipboardItem::new_string("http://127.0.0.1:9/a.bin".into());
    stage.app(|cx| cx.write_to_clipboard(link));
    stage.press("secondary-v");
    stage.wait_for("add-queued-item-1");
}

#[gpui_kit::test]
fn an_unapproved_script_is_asked_about_before_anything_is_added(cx: &mut TestAppContext) {
    let mut stage = Stage::new(&json!({}), 1024., cx);
    stage.draw(|window, cx| super::open(Seed::default(), window, cx));
    stage.wait_for("add-task-urls");
    stage.input("http://127.0.0.1:9/one.bin");
    stage.click("add-toggle-adv");
    to_the_end(&mut stage);
    stage.click("add-script-override");
    to_the_end(&mut stage);
    stage.click("add-script-command");
    stage.input("/usr/bin/true");
    stage.click("add-submit-btn");
    stage.wait_for("add-script-yes");
    assert!(links(&mut stage).is_empty());
}
