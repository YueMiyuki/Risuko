use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::LayoutDirection;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{point, px, AppContext as _, TestAppContext, WindowOptions};
use risuko_core::i18n::I18n;
use risuko_core::paths::AppPaths;
use risuko_core::RisukoCore;
use risuko_desktop::shell::ShellBus;
use risuko_desktop::ui::clip_prompt_view::ClipPromptView;
use risuko_desktop::ui::flyout_view::FlyoutView;
use risuko_desktop::ui::workspace_view::WorkspaceView;
use serde_json::json;

fn temp_core(accept_legal: bool) -> (tempfile::TempDir, Arc<RisukoCore>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::with_root(dir.path().to_path_buf());
    let core = RisukoCore::boot_with_paths(paths, false).expect("boot core");
    if accept_legal {
        let c = core.clone();
        core.runtime_handle().block_on(async move {
            let _ = c
                .save_preference(json!({ "legal-disclaimer-accepted": true }), true)
                .await;
        });
    }
    (dir, core)
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

fn extract_i18n_literals(src: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let markers = [".t(\"", ".t_args(\"", "label_key: \""];
    for marker in markers {
        let mut rest = src;
        while let Some(pos) = rest.find(marker) {
            let after = &rest[pos + marker.len()..];
            if let Some(end) = after.find('"') {
                let key = &after[..end];
                if !key.contains('{') && (key.contains('.') || key.contains(':')) {
                    keys.push(key.to_string());
                }
                rest = &after[end + 1..];
            } else {
                break;
            }
        }
    }
    keys
}

#[test]
fn all_i18n_keys_in_rust_sources_exist_in_en_us_and_zh_cn() {
    let en = I18n::new("en-US");
    let zh = I18n::new("zh-CN");
    assert_eq!(en.t("task.all"), "All");
    assert_ne!(zh.t("task.all"), "task.all");
    assert_eq!(en.t("app.add-task"), "Add Task");
    assert_eq!(en.t("subnav.preferences"), "Preferences");

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let pref_src = fs::read_to_string(manifest_dir.join("src/ui/preferences_view.rs"))
        .expect("read preferences_view.rs");
    assert!(
        !pref_src.contains("\"app.preferences\""),
        "preferences page header must use subnav.preferences without trailing ellipsis"
    );
    let mut files = Vec::new();
    collect_rs_files(&manifest_dir.join("src"), &mut files);
    collect_rs_files(&manifest_dir.join("../risuko-core/src"), &mut files);
    assert!(!files.is_empty());

    let mut missing = Vec::new();
    for file in files {
        let content = fs::read_to_string(&file).expect("read rs source");
        for key in extract_i18n_literals(&content) {
            if en.raw(&key).is_none() || zh.raw(&key).is_none() {
                missing.push(format!("{}: {key}", file.display()));
            }
        }
    }

    for cat in [
        "appearance",
        "language",
        "network",
        "tracker",
        "directories",
        "download",
        "media",
        "stats",
        "task-routing",
        "notifications",
        "low-speed",
        "system",
        "engine",
        "dns",
        "logs",
        "bittorrent",
        "ports",
        "ftp",
        "usenet",
        "g2-gnutella",
    ] {
        let k = format!("sync.category-{cat}");
        assert!(en.raw(&k).is_some(), "missing en-US key {k}");
        assert!(zh.raw(&k).is_some(), "missing zh-CN key {k}");
    }

    assert!(
        missing.is_empty(),
        "missing translation keys:\n{}",
        missing.join("\n")
    );
}

#[gpui_kit::test]
fn legal_gate_accept_dismisses_overlay(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(false);
    let (handle, _) = cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(ShellBus::new());
        risuko_desktop::shell::app_menu::install_app_menus_and_keys(cx, &core.i18n());
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| WorkspaceView::new(core.clone(), window, cx))
        })
        .expect("open window")
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("legal-gate-overlay").is_some());
        window.click("legal-accept", cx);
        window.render_frame(cx);
        assert!(window.try_find("legal-gate-overlay").is_none());
        assert!(window.try_find("sidebar").is_some());
    })
    .expect("update window");
}

#[gpui_kit::test]
fn sidebar_navigation_and_dialogs(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true);
    let (handle, _) = cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(ShellBus::new());
        risuko_desktop::shell::app_menu::install_app_menus_and_keys(cx, &core.i18n());
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| WorkspaceView::new(core.clone(), window, cx))
        })
        .expect("open window")
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("tasks-view").is_some());

        window.click("nav-share", cx);
        window.render_frame(cx);
        assert!(window.try_find("share-view").is_some());

        window.click("nav-stats", cx);
        window.render_frame(cx);
        assert!(window.try_find("stats-view").is_some());

        window.click("nav-health", cx);
        window.render_frame(cx);
        assert!(window.try_find("health-view").is_some());

        window.click("nav-preferences", cx);
        window.render_frame(cx);
        assert!(window.try_find("preferences-view").is_some());

        window.click("sidebar-add-task", cx);
        window.render_frame(cx);
        assert!(window.try_find("add-task-dialog").is_some());

        window.click("add-tab-mirrors", cx);
        window.render_frame(cx);
        assert!(window.try_find("add-task-dialog").is_some());

        window.click_at("workspace-modal-backdrop", point(px(16.), px(16.)), cx);
        window.render_frame(cx);
    })
    .expect("update window");

    cx.executor().advance_clock(Duration::from_millis(220));

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("add-task-dialog").is_none());
        assert!(window.try_find("workspace-modal-backdrop").is_none());

        window.click("nav-about", cx);
        window.render_frame(cx);
        assert!(window.try_find("about-dialog").is_some());
        assert!(window.try_find("workspace-modal-backdrop").is_some());
    })
    .expect("update window");

    cx.executor().advance_clock(Duration::from_millis(220));

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("about-dialog", cx);
        window.render_frame(cx);
    })
    .expect("update window");

    cx.executor().advance_clock(Duration::from_millis(220));

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("about-dialog").is_some(),
            "clicking inside About dialog must keep it open"
        );

        window.click_at("workspace-modal-backdrop", point(px(16.), px(16.)), cx);
        window.render_frame(cx);
    })
    .expect("update window");

    cx.executor().advance_clock(Duration::from_millis(220));

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("about-dialog").is_none(),
            "clicking outside About dialog must close it"
        );
        assert!(window.try_find("workspace-modal-backdrop").is_none());

        window.click("nav-about", cx);
        window.render_frame(cx);
        assert!(window.try_find("about-dialog").is_some());
        window.press("escape", cx);
        window.render_frame(cx);
    })
    .expect("update window");

    cx.executor().advance_clock(Duration::from_millis(220));

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("about-dialog").is_none(),
            "pressing Escape must close About dialog"
        );

        for id in [
            "filter-active",
            "filter-waiting",
            "filter-complete",
            "filter-stopped",
            "filter-scheduled",
            "filter-all",
        ] {
            window.click(id, cx);
            window.render_frame(cx);
            assert!(window.try_find("tasks-view").is_some());
            assert!(window.try_find("task-filter-title").is_some());
        }

        window.click("nav-preferences", cx);
        window.render_frame(cx);
        assert!(window.try_find("pref-page-title").is_some());
        for id in [
            "pref-tab-basic",
            "pref-tab-appearance",
            "pref-tab-advanced",
            "pref-tab-usenet",
            "pref-tab-sinks",
            "pref-tab-sync",
        ] {
            window.click(id, cx);
            window.render_frame(cx);
            assert!(window.try_find("preferences-view").is_some());
        }
    })
    .expect("update window");
}

#[gpui_kit::test]
fn preferences_rtl_language_switches_layout_direction(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true);
    let (handle, _) = cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(ShellBus::new());
        risuko_desktop::shell::app_menu::install_app_menus_and_keys(cx, &core.i18n());
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| WorkspaceView::new(core.clone(), window, cx))
        })
        .expect("open window")
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(LayoutDirection::global(cx), LayoutDirection::Ltr);

        window.click("nav-preferences", cx);
        window.render_frame(cx);
        assert!(window.try_find("preferences-view").is_some());

        window.click("pref-tab-appearance", cx);
        window.render_frame(cx);
        assert!(window.try_find("lang-ar").is_some());

        risuko_desktop::ui::theme::apply_risuko_theme(
            &json!({ "locale": "ar", "theme": "dark" }),
            gpui_kit::WindowAppearance::Dark,
            cx,
        );
        assert_eq!(LayoutDirection::global(cx), LayoutDirection::Rtl);
        window.render_frame(cx);
    })
    .expect("update window");
}

#[gpui_kit::test]
fn flyout_and_clip_prompt_render_cleanly(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true);
    let (fly_handle, clip_handle) = cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(ShellBus::new());
        let (f, _) = gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| FlyoutView::new(core.clone(), window, cx))
        })
        .expect("open flyout");
        let (c, _) = gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                ClipPromptView::new(
                    core.clone(),
                    "https://example.com/archive.zip".to_string(),
                    window,
                    cx,
                )
            })
        })
        .expect("open clip prompt");
        (f, c)
    });

    cx.update_window(fly_handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .expect("render flyout");

    cx.update_window(clip_handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .expect("render clip prompt");
}
