use gpui_kit::TestAppContext;
use risuko_core::tasks::DetailParts;
use serde_json::json;

use crate::ui::kit::toast;
use crate::ui::stage::Stage;

#[gpui_kit::test]
fn a_mirror_typed_but_not_added_is_saved(cx: &mut TestAppContext) {
    let mut stage = Stage::new(&json!({}), 1024., cx);
    let gid = stage.add_paused(&["file.bin"]).remove(0);
    stage.draw(|window, cx| super::open(gid.clone(), window, cx));
    stage.click("edit-tab-Sources");
    stage.click("edit-mirror-draft");
    stage.input("http://127.0.0.1:9/mirror.bin");
    stage.click("edit-save");
    stage.until("the save", |stage| stage.find("edit-task-dialog").is_none());

    let asked = stage.core.task_detail(&gid, DetailParts::ALL);
    let detail = stage.core.runtime_handle().block_on(asked).expect("detail");
    let uris: Vec<_> = detail.mirrors.iter().map(|m| m.uri.as_str()).collect();
    assert_eq!(
        uris,
        [
            "http://127.0.0.1:9/file.bin",
            "http://127.0.0.1:9/mirror.bin"
        ]
    );
    let kind = stage.last_toast().map(|(kind, _)| kind);
    assert_eq!(kind, Some(toast::Kind::Success));
}
