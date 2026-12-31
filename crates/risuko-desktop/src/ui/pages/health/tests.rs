use gpui_kit::{px, TestAppContext};
use serde_json::json;

use super::logs_view::{choose_filter_layout, FilterLayout};
use crate::shell::{Command, Place};
use crate::ui::kit::HEADER_HEIGHT;
use crate::ui::spacing::{gap, inset};
use crate::ui::stage::Stage;

#[test]
fn log_filters_pick_inline_stacked_or_compact_by_available_width() {
    let tabs = px(100.);
    let file = px(260.);
    let level = px(110.);
    assert_eq!(
        choose_filter_layout(px(800.), tabs, file, level),
        FilterLayout::Inline { search: px(200.) }
    );
    assert_eq!(
        choose_filter_layout(px(690.), tabs, file, level),
        FilterLayout::Inline { search: px(180.) }
    );
    assert_eq!(
        choose_filter_layout(px(600.), tabs, file, level),
        FilterLayout::Stacked
    );
    assert_eq!(
        choose_filter_layout(px(460.), tabs, file, level),
        FilterLayout::Compact
    );
}

#[gpui_kit::test]
fn health_toolbar_clears_header_divider_and_file_picker_fits_size(cx: &mut TestAppContext) {
    let prefs = json!({
        "locale": "zh-CN",
        "font-family": "mono",
        "ui-sidebar-style": "classic",
        "ui-chrome-borders": true,
    });
    let mut stage = Stage::new(&prefs, 1120., cx);
    let folder = stage.core.log_dir.clone();
    std::fs::create_dir_all(&folder).expect("log folder");
    let sample = "2099-01-01T10:00:00.000Z  INFO risuko: entry\n".repeat(400);
    std::fs::write(folder.join("risuko.2099-01-02.log"), &sample).expect("write log");
    std::fs::write(folder.join("risuko.2099-01-01.log"), "").expect("write empty log");

    stage.app(|cx| Command::Go(Place::Health).send(cx));
    let toolbar = stage.wait_for("health-toolbar");
    let checks_tab = stage.wait_for("health-tab-checks");
    assert!(
        toolbar.top() >= HEADER_HEIGHT + px(1.),
        "toolbar starts below the header and its border divider"
    );
    assert!(
        checks_tab.top() >= toolbar.top() + inset::WELL,
        "tabs clear the header divider by at least inset::WELL"
    );

    stage.click("health-tab-logs");
    stage.wait_for("log-row-400");
    let logs_tab = stage.wait_for("health-tab-logs");
    let file_picker = stage.wait_for("log-file-picker");
    let level_picker = stage.wait_for("log-level-picker");
    let search = stage.wait_for("log-search");

    assert!(file_picker.top() >= toolbar.top() + inset::WELL);
    assert!(
        (file_picker.top() - logs_tab.top()).abs() <= px(4.),
        "filters stay inline with the tabs on a wide window"
    );
    assert!(
        (search.top() - file_picker.top()).abs() <= px(4.),
        "search stays on the same row as the pickers on a wide window"
    );
    assert!(
        file_picker.left() - logs_tab.right() >= gap::REGION,
        "tabs and log filters stay separated by at least gap::REGION"
    );
    assert!(
        file_picker.size.width > px(220.),
        "mono file picker grows past the old 206px width to fit filename and size"
    );
    assert!(level_picker.left() > file_picker.right());
}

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
