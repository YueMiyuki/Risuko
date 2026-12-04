use std::sync::Arc;

use gpui_kit::base::LayoutDirection;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};
use risuko_core::paths::AppPaths;
use risuko_core::RisukoCore;
use risuko_desktop::shell::ShellBus;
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
fn sidebar_navigation_and_add_task_dialog(cx: &mut TestAppContext) {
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

        window.click("add-tab-curl", cx);
        window.render_frame(cx);
        assert!(window.try_find("parse-curl-btn").is_some());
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
        assert!(window.try_find("lang-ar").is_some());

        risuko_desktop::ui::theme::apply_risuko_theme(
            &json!({ "locale": "ar", "theme": "dark" }),
            gpui_kit::WindowAppearance::Dark,
            cx,
        );
        assert_eq!(LayoutDirection::global(cx), LayoutDirection::Rtl);
    })
    .expect("update window");
}
