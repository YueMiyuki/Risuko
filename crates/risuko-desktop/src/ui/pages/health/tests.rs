use gpui_kit::TestAppContext;
use serde_json::json;

use crate::shell::{Command, Place};
use crate::ui::stage::Stage;

#[gpui_kit::test]
fn checks_report_and_the_log_follows_until_scrolled_up(cx: &mut TestAppContext) {
    let mut stage = Stage::new(&json!({}), 1000., cx);
    let folder = stage.core.log_dir.clone();
    std::fs::create_dir_all(&folder).expect("log folder");
    let file = folder.join("risuko.2099-01-01.log");
    let lines = |range: std::ops::RangeInclusive<usize>| -> String {
        range
            .map(|n| format!("2099-01-01T10:00:00.000Z  INFO risuko: line {n}\n"))
            .collect()
    };
    std::fs::write(&file, lines(1..=300)).expect("write log");

    stage.app(|cx| Command::Go(Place::Health).send(cx));
    // Disk is healthy or not by the machine, the general group always reports
    stage.until("the general checks", |stage| {
        stage.find("health-count-general-Ok").is_some()
    });
    stage.click("health-copy");
    assert!(stage.last_toast().is_some());

    stage.click("health-tab-logs");
    stage.wait_for("log-row-300");
    assert!(stage.find("log-row-1").is_none());

    let append = |text: String| {
        let before = std::fs::read_to_string(&file).expect("read log");
        std::fs::write(&file, before + &text).expect("append");
    };
    let copied = |stage: &mut Stage<'_>| {
        stage.app(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
    };
    let clock = stage.app(|cx| cx.background_executor().clone());
    let poll = || clock.advance_clock(std::time::Duration::from_secs(1));
    append(lines(301..=301));
    stage.until("the new line", |stage| {
        poll();
        stage.find("log-row-301").is_some()
    });

    stage.click("log-row-301");
    stage.press("up");
    stage.press("enter");
    assert_eq!(
        copied(&mut stage),
        Some(lines(300..=300).trim_end().to_string())
    );
    // A filter keeps the same line selected, wherever it moves in the list
    stage.click("log-search");
    stage.input("e 30");
    stage.wait_for("log-row-30");
    stage.app(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(String::new())));
    stage.press("tab");
    stage.press("enter");
    assert_eq!(
        copied(&mut stage),
        Some(lines(300..=300).trim_end().to_string())
    );
    stage.click("log-search");
    stage.press("secondary-a");
    stage.press("backspace");
    stage.press("tab");
    stage.press("home");
    stage.wait_for("log-row-1");
    stage.wait_for("log-newest");
    append(lines(302..=302));
    for _ in 0..10 {
        poll();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(stage.find("log-row-1").is_some());
    stage.click("log-newest");
    stage.until("following again", |stage| {
        poll();
        stage.find("log-row-302").is_some()
    });
}
