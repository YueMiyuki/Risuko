use gpui_kit::TestAppContext;
use serde_json::json;

use super::form::tiers;
use super::{is_open, open};
use crate::ui::stage::Stage;

#[test]
fn empty_lines_split_trackers_into_tiers() {
    let text = "udp://a\n  udp://b \n\n\nudp://c\n";
    assert_eq!(tiers(text), [vec!["udp://a", "udp://b"], vec!["udp://c"]]);
    assert!(tiers(" \n").is_empty());
}

#[gpui_kit::test]
fn a_dropped_folder_becomes_a_torrent_next_to_it(cx: &mut TestAppContext) {
    let mut stage = Stage::new(&json!({}), 1000., cx);
    let folder = stage.dir().join("photos");
    std::fs::create_dir(&folder).expect("folder");
    std::fs::write(folder.join("a.jpg"), vec![7; 40_000]).expect("file");
    stage.draw(open);
    stage.wait_for("ctor-source");
    // A key right before it must not make the window miss the drop
    stage.press("tab");
    stage.drop_file(folder);
    stage.draw(|window, cx| {
        let dialog = crate::ui::kit::modal::raise::<super::CreateTorrent>(window, cx);
        let dialog = dialog.expect("dialog");
        dialog.update(cx, |dialog, _| dialog.form.is_seeding = false);
    });
    stage.click("ctor-submit");
    stage.wait_for("ctor-result");
    assert!(stage.dir().join("photos.torrent").is_file());
    stage.click("ctor-done");
    stage.until("closed", |stage| {
        !stage.draw(|window, cx| is_open(window, cx))
    });
}
