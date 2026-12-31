pub mod clip_prompt;
pub mod dialogs;
pub mod files;
pub mod flyout;
pub mod folder;
pub mod frame;
pub mod kit;
pub mod pages;
mod paragraph;
pub mod prefs;
pub mod settings;
pub mod shared;
pub mod spacing;
#[cfg(test)]
pub mod stage;
pub mod system;
pub mod tasks;
pub mod theme;

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use gpui_kit::component::input::AnyInputState;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{point, px, TestAppContext};
    use risuko_core::i18n::I18n;
    use risuko_core::tasks::TaskQuery;
    use serde_json::json;

    use super::stage::Stage;
    use crate::shell::{Command, TaskAct};

    fn text_keys(dir: &Path, spaces: &[String], found: &mut Vec<String>) {
        for entry in fs::read_dir(dir).expect("read sources") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                text_keys(&path, spaces, found);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let source = fs::read_to_string(&path).expect("read source");
                let words = source.split('"').filter(|word| {
                    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '.';
                    word.chars().all(is_word) && !word.ends_with(['.', '-'])
                });
                let keys = words.filter(|word| {
                    let space = word.split_once('.').map(|(space, _)| space);
                    space.is_some_and(|space| spaces.iter().any(|known| known == space))
                });
                found.extend(keys.map(str::to_string));
            }
        }
    }

    #[test]
    fn every_text_the_sources_name_is_translated() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let files = fs::read_dir(root.join("../../src/shared/locales/en-US")).expect("locale");
        let names = files.map(|file| file.expect("file").path());
        let spaces: Vec<String> = names
            .filter_map(|path| Some(path.file_stem()?.to_str()?.to_string()))
            .collect();
        let mut keys = Vec::new();
        text_keys(&root.join("src"), &spaces, &mut keys);
        text_keys(&root.join("../risuko-core/src"), &spaces, &mut keys);
        assert!(keys.len() > 500);
        keys.retain(|key| !key.starts_with("app.risuko") && key != "app.tar.gz");
        for locale in ["en-US", "zh-CN", "zh-TW"] {
            let texts = I18n::new(locale);
            let missing: Vec<_> = keys.iter().filter(|key| texts.raw(key).is_none()).collect();
            assert!(missing.is_empty(), "{locale}: {missing:?}");
        }
    }

    #[gpui_kit::test]
    fn the_terms_come_before_everything(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({ "legal-accepted": false }), 1100., cx);
        stage.click("legal-accept");
        stage.until("saved terms", |stage| {
            stage.setting("legal-accepted") == json!(true)
        });
        stage.until("closed terms", |stage| stage.find("legal-accept").is_none());
    }

    #[gpui_kit::test]
    fn every_page_opens_and_arabic_mirrors_the_window(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({ "locale": "ar" }), 1100., cx);
        for page in ["share", "soulseek", "stats", "health", "preferences"] {
            stage.click(&format!("nav-{page}"));
            stage.wait_for("page-title");
        }
        let sidebar = stage.wait_for("sidebar-add-task");
        let brand = stage.wait_for("sidebar-brand");
        let title = stage.wait_for("page-title");
        assert!(sidebar.left() > title.right());
        assert!(brand.left() > title.right());
    }

    #[gpui_kit::test]
    fn a_row_opens_its_details_and_escape_closes_them(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({}), 1200., cx);
        let gids = stage.add_paused(&["one.iso", "two.iso"]);
        let gid = gids[0].clone();
        stage.wait_for(&format!("task-row-{gid}"));
        stage.app(|cx| Command::Task(TaskAct::Details, gid).send(cx));
        stage.wait_for("detail-gid");
        stage.press("escape");
        stage.until("closed details", |stage| stage.find("detail-gid").is_none());
        assert!(stage.find(&format!("task-row-{}", gids[1])).is_some());
    }

    #[gpui_kit::test]
    fn a_task_dragged_below_another_stays_there(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({}), 1100., cx);
        let gids = stage.add_paused(&["one.iso", "two.iso"]);
        let [first, second] = [0, 1].map(|place: usize| format!("task-row-{}", gids[place]));
        let (from, to) = (stage.wait_for(&first), stage.wait_for(&second));
        assert!(from.top() < to.top());
        let grip = point(from.left() + px(4.), from.center().y);
        let below = point(grip.x, to.bottom() - px(2.));
        stage.draw(|window, cx| window.drag(grip, below, cx));
        assert!(stage.wait_for(&second).top() < stage.wait_for(&first).top());
        stage.until("the saved order", |stage| {
            let core = stage.core.clone();
            let query = TaskQuery::default();
            let list = core.runtime_handle().block_on(core.list_tasks(&query));
            list.is_ok_and(|list| list.tasks[0].gid == gids[1])
        });
    }

    #[gpui_kit::test]
    fn tab_leaves_a_field_with_several_lines(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({}), 1100., cx);
        stage.click("sidebar-add-task");
        let is_in_links = |stage: &mut Stage| {
            stage.draw(|window, cx| {
                matches!(window.focused_input(cx), Some(AnyInputState::Textarea(_)))
            })
        };
        stage.until("focused links", is_in_links);
        stage.press("tab");
        assert!(!is_in_links(&mut stage));
        stage.press("shift-tab");
        assert!(is_in_links(&mut stage));
    }

    #[gpui_kit::test]
    fn enter_answers_a_dialog_but_not_from_its_checkbox(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({}), 1100., cx);
        let gid = stage.add_paused(&["one.iso"]).remove(0);
        let row = format!("task-row-{gid}");
        stage.wait_for(&row);
        stage.app(|cx| Command::Task(TaskAct::Delete, gid.clone()).send(cx));
        stage.wait_for("delete-yes");
        stage.press("tab");
        stage.press("enter");
        assert!(stage.find("delete-yes").is_some());
        stage.press("escape");
        stage.until("a closed dialog", |stage| {
            stage.find("delete-yes").is_none()
        });
        assert!(stage.find(&row).is_some());
        stage.app(|cx| Command::Task(TaskAct::Delete, gid).send(cx));
        stage.wait_for("delete-yes");
        stage.press("enter");
        stage.until("a deleted task", |stage| stage.find(&row).is_none());
    }

    #[gpui_kit::test]
    fn a_speed_limit_without_a_number_leads_to_its_field(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({}), 1100., cx);
        stage.click("toggle-max-speed");
        stage.wait_for("pref-max-overall-download-limit");
    }

    #[gpui_kit::test]
    fn a_changed_setting_shows_at_once_and_is_saved(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({}), 1100., cx);
        stage.click("nav-preferences");
        stage.click("pref-tab-Downloads");
        stage.click("pref-auto-retry");
        assert!(stage.find("pref-auto-retry-interval").is_some());
        stage.until("saved setting", |stage| {
            stage.setting("auto-retry") == json!(true)
        });
        stage.until("told", |stage| stage.last_toast().is_some());
    }

    #[gpui_kit::test]
    fn the_sidebar_logo_stays_visible_in_modern_and_rail(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({}), 1100., cx);
        let brand = stage.wait_for("sidebar-brand");
        let add = stage.wait_for("sidebar-add-task");
        assert!(brand.bottom() <= add.top());
        if cfg!(target_os = "macos") {
            assert!(brand.size.height >= px(68.));
        }
        stage.app(|cx| Command::FindSetting("Narrow sidebar".to_string()).send(cx));
        stage.click("pref-sidebar-collapsed");
        stage.until("rail sidebar", |stage| {
            stage.wait_for("sidebar-brand").size.width <= px(80.)
        });
    }

    #[gpui_kit::test]
    fn classic_preset_applies_classic_layout_and_customization_tracks_custom(
        cx: &mut TestAppContext,
    ) {
        let mut stage = Stage::new(&json!({}), 1100., cx);
        stage.app(|cx| Command::FindSetting("ui".to_string()).send(cx));
        stage.wait_for("layout-preset-default");
        stage.wait_for("layout-preset-classic");
        assert!(stage.find("layout-preset-custom-note").is_none());
        assert!(stage.find("sidebar-speed-card").is_none());
        assert!(stage.find("pref-top-tabs").is_none());

        stage.click("layout-preset-classic");
        stage.wait_for("sidebar-speed-card");
        stage.wait_for("pref-top-tabs");
        stage.until("classic preset saved", |stage| {
            stage.setting("ui-sidebar-style") == json!("classic")
                && stage.setting("ui-task-toolbar") == json!("classic")
                && stage.setting("ui-task-row-layout") == json!("classic")
                && stage.setting("ui-task-pagination") == json!(true)
                && stage.setting("ui-settings-nav") == json!("tabs")
                && stage.setting("ui-chrome-borders") == json!(true)
        });
        assert!(stage.find("layout-preset-custom-note").is_none());

        stage.click("pref-ui-chrome-borders");
        stage.wait_for("layout-preset-custom-note");
        stage.until("custom border saved", |stage| {
            stage.setting("ui-chrome-borders") == json!(false)
        });

        stage.click("layout-preset-default");
        stage.until("default preset restored", |stage| {
            stage.setting("ui-sidebar-style") == json!("modern")
                && stage.setting("ui-task-pagination") == json!(false)
                && stage.setting("ui-settings-nav") == json!("sidebar")
                && stage.find("sidebar-speed-card").is_none()
                && stage.find("pref-top-tabs").is_none()
                && stage.find("layout-preset-custom-note").is_none()
        });
    }

    #[gpui_kit::test]
    fn classic_tasks_show_toolbar_pagination_and_open_details(cx: &mut TestAppContext) {
        let classic = json!({
            "ui-sidebar-style": "classic",
            "ui-task-toolbar": "classic",
            "ui-task-row-layout": "classic",
            "ui-task-pagination": true,
            "ui-task-page-size": 10,
            "ui-settings-nav": "tabs",
            "ui-chrome-borders": true,
        });
        let mut stage = Stage::new(&classic, 1200., cx);
        let names: Vec<String> = (1..=12).map(|i| format!("archive-{i:02}.iso")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let gids = stage.add_paused(&refs);

        stage.wait_for("sidebar-speed-card");
        stage.wait_for("task-classic-toolbar");
        stage.wait_for("toolbar-sort-btn");
        stage.wait_for("toolbar-pagesize-btn");
        stage.wait_for("task-pagination");
        stage.wait_for(&format!("task-row-{}", gids[0]));
        assert!(stage.find(&format!("task-row-{}", gids[10])).is_none());

        stage.click("pagination-next");
        stage.wait_for(&format!("task-row-{}", gids[10]));
        assert!(stage.find(&format!("task-row-{}", gids[0])).is_none());

        stage.click("pagination-prev");
        stage.wait_for(&format!("task-row-{}", gids[0]));

        let gid = gids[0].clone();
        stage.app(|cx| Command::Task(TaskAct::Details, gid).send(cx));
        stage.wait_for("detail-gid");
        stage.press("escape");
        stage.until("closed details", |stage| stage.find("detail-gid").is_none());
    }
}
