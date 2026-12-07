use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use gpui_kit::base::LayoutDirection;
use gpui_kit::component::theme::Theme;
use gpui_kit::component::WindowExt as _;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    point, px, size, AppContext as _, Bounds, ClipboardItem, TestAppContext, WindowBounds,
    WindowOptions,
};
use risuko_core::i18n::I18n;
use risuko_core::paths::AppPaths;
use risuko_core::RisukoCore;
use risuko_desktop::shell::windows::WindowRegistry;
use risuko_desktop::shell::ShellBus;
use risuko_desktop::ui::clip_prompt_view::ClipPromptView;
use risuko_desktop::ui::flyout_view::FlyoutView;
use risuko_desktop::ui::toast::{LastToast, ToastKind};
use risuko_desktop::ui::workspace_view::WorkspaceView;
use serde_json::json;

static GLOBAL_ENGINE_TEST_LOCK: Mutex<()> = Mutex::new(());

struct TestCoreGuard {
    _lock: MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
}

fn temp_core(accept_legal: bool) -> Result<(TestCoreGuard, Arc<RisukoCore>), String> {
    let lock = GLOBAL_ENGINE_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
    let paths = AppPaths::with_root(dir.path().to_path_buf());
    let core = RisukoCore::boot_with_paths(paths, false).map_err(|e| format!("boot core: {e}"))?;
    if accept_legal {
        let c = core.clone();
        core.runtime_handle().block_on(async move {
            let _ = c
                .save_preference(json!({ "legal-accepted": true }), true)
                .await;
        });
    }
    Ok((
        TestCoreGuard {
            _lock: lock,
            _dir: dir,
        },
        core,
    ))
}

fn open_workspace(
    cx: &mut TestAppContext,
    core: &Arc<RisukoCore>,
    bus: ShellBus,
    opts: WindowOptions,
) -> Result<gpui_kit::AnyWindowHandle, String> {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        cx.set_global(bus);
        risuko_desktop::shell::app_menu::install_app_menus_and_keys(cx, &core.i18n());
        let core = core.clone();
        gpui_kit::open_window(opts, cx, move |window, cx| {
            cx.new(|cx| WorkspaceView::new(core.clone(), window, cx))
        })
        .map(|(h, _)| h)
        .map_err(|e| format!("open window: {e}"))
    })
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
    let legal_src = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/ui/dialogs/legal_gate.rs"),
    )
    .expect("read legal_gate.rs");
    assert!(legal_src.contains("https://risuko.app/legal/privacy"));
    assert!(legal_src.contains("https://risuko.app/legal/terms"));
    assert!(!legal_src.contains("https://risuko.app/privacy\""));
    assert!(!legal_src.contains("https://risuko.app/terms\""));

    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(false).expect("temp core");
    let handle =
        open_workspace(cx, &core, ShellBus::new(), WindowOptions::default()).expect("open window");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("legal-gate-overlay").is_some());
        window.click("legal-accept", cx);
        window.render_frame(cx);
        assert!(window.try_find("legal-gate-overlay").is_none());
        assert!(window.try_find("sidebar").is_some());
    })
    .expect("update window");

    let mut persisted = false;
    for _ in 0..40 {
        if core
            .get_config()
            .ok()
            .and_then(|c| c.get("legal-accepted").and_then(|v| v.as_bool()))
            .unwrap_or(false)
        {
            persisted = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        persisted,
        "accepting legal gate must persist legal-accepted"
    );
}

#[gpui_kit::test]
fn sidebar_navigation_and_dialogs(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    let handle =
        open_workspace(cx, &core, ShellBus::new(), WindowOptions::default()).expect("open window");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("tasks-view").is_some());
        for (nav, view) in [
            ("nav-share", "share-view"),
            ("nav-stats", "stats-view"),
            ("nav-health", "health-view"),
            ("nav-preferences", "preferences-view"),
        ] {
            window.click(nav, cx);
            window.render_frame(cx);
            assert!(window.try_find(view).is_some());
        }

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
    let (_tmp, core) = temp_core(true).expect("temp core");
    let handle =
        open_workspace(cx, &core, ShellBus::new(), WindowOptions::default()).expect("open window");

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
    let (_tmp, core) = temp_core(true).expect("temp core");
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

#[gpui_kit::test]
fn create_torrent_health_bounds_and_preferences_layout(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            size(px(860.), px(640.)),
        ))),
        ..Default::default()
    };
    let (handle, _) = cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        cx.set_global(ShellBus::new());
        risuko_desktop::shell::app_menu::install_app_menus_and_keys(cx, &core.i18n());
        risuko_desktop::ui::theme::apply_risuko_theme(
            &json!({ "theme": "dark", "font-family": "mono" }),
            gpui_kit::WindowAppearance::Dark,
            cx,
        );
        let theme = Theme::global(cx);
        assert_eq!(theme.radius, px(6.0));
        assert_eq!(theme.radius_lg, px(8.0));
        assert_eq!(theme.colors.primary_foreground, gpui_kit::white());
        assert_eq!(theme.colors.switch_thumb, gpui_kit::white());

        gpui_kit::open_window(opts, cx, |window, cx| {
            cx.new(|cx| WorkspaceView::new(core.clone(), window, cx))
        })
        .expect("open window")
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        window.click("sidebar-add-task", cx);
        window.render_frame(cx);
        assert!(window.try_find("add-task-dialog").is_some());

        window.click("add-open-create-torrent", cx);
        window.render_frame(cx);
        assert!(
            window.try_find("create-torrent-dialog").is_some(),
            "clicking Create Torrent inside Add Task must open CreateTorrentView"
        );

        window.press("escape", cx);
        window.render_frame(cx);
    })
    .expect("create torrent transition");

    cx.executor().advance_clock(Duration::from_millis(220));

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("create-torrent-dialog").is_none());

        window.click("nav-health", cx);
        window.render_frame(cx);
        let vw = window.viewport_size().width;
        let run_all = window
            .try_find("health-full")
            .expect("health-full button must exist");
        let logs_btn = window
            .try_find("health-toggle-logs")
            .expect("health-toggle-logs button must exist");
        assert!(
            run_all.bounds().right() <= vw,
            "health-full button overflows viewport: right={:?}, viewport={:?}",
            run_all.bounds().right(),
            vw
        );
        assert!(
            logs_btn.bounds().right() <= vw,
            "health-toggle-logs button overflows viewport: right={:?}, viewport={:?}",
            logs_btn.bounds().right(),
            vw
        );

        window.click("nav-preferences", cx);
        window.render_frame(cx);
        window.render_frame(cx);
        for id in [
            "pref-tab-basic",
            "pref-tab-appearance",
            "pref-tab-advanced",
            "pref-tab-usenet",
            "pref-tab-sinks",
            "pref-tab-sync",
        ] {
            let tab = window.try_find(id).expect("pref tab must exist");
            assert!(
                tab.bounds().right() <= vw,
                "pref tab {id} overflows viewport: right={:?}, viewport={:?}",
                tab.bounds().right(),
                vw
            );
        }

        window.click("pref-tab-appearance", cx);
        window.render_frame(cx);
        for id in ["theme-card-auto", "theme-card-light", "theme-card-dark"] {
            assert!(window.try_find(id).is_some(), "missing {id}");
        }

        window.click("pref-tab-advanced", cx);
        window.render_frame(cx);
        assert!(window.try_find("sw-doh-enable").is_some());
        window.click("sw-doh-enable", cx);
        window.render_frame(cx);
    })
    .expect("health and preferences assertions");
}

fn press_mod(window: &mut gpui_kit::Window, key: &str, cx: &mut gpui_kit::App) {
    #[cfg(target_os = "macos")]
    let combo = format!("cmd-{key}");
    #[cfg(not(target_os = "macos"))]
    let combo = format!("ctrl-{key}");
    window.press(&combo, cx);
}

#[gpui_kit::test]
fn cmd_q_confirms_quit_and_add_task_enter_stages_items(cx: &mut TestAppContext) {
    let modals_src = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/ui/dialogs/modals.rs"),
    )
    .expect("read modals.rs");
    assert!(
        !modals_src.contains("(\"taskName\", \"\")"),
        "delete confirmation must pass real task name"
    );

    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    let handle =
        open_workspace(cx, &core, ShellBus::new(), WindowOptions::default()).expect("open window");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("sidebar-add-task", cx);
        window.render_frame(cx);
        assert!(window.try_find("add-task-dialog").is_some());
        assert!(window.try_find("add-queue-empty").is_some());
        assert!(window.try_find("add-queued-item-0").is_none());

        window.input("https://example.com/discard.zip", cx);
        window.render_frame(cx);
        press_mod(window, "a", cx);
        window.press("backspace", cx);
        window.render_frame(cx);
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(window.try_find("add-queued-item-0").is_none());
        assert!(window.try_find("add-queue-empty").is_some());

        cx.write_to_clipboard(ClipboardItem::new_string(
            "https://example.com/archive.zip".to_string(),
        ));
        press_mod(window, "v", cx);
    })
    .expect("paste draft");
    cx.executor().run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("add-queued-item-0").is_some());
        assert!(window.try_find("add-queue-empty").is_none());
        assert!(window.try_find("add-task-dialog").is_some());

        window.input("https://example.com/second.tar.gz", cx);
        window.render_frame(cx);
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(window.try_find("add-queued-item-1").is_some());
        assert!(window.try_find("add-task-dialog").is_some());

        window.click("add-rm-item-0", cx);
        window.render_frame(cx);
        assert!(window.try_find("add-queued-item-1").is_none());

        window.input("https://example.com/third.iso", cx);
        window.render_frame(cx);
        press_mod(window, "enter", cx);
        window.render_frame(cx);
        assert!(window.try_find("add-queued-item-1").is_some());

        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.try_find("add-task-dialog").is_some());
    })
    .expect("add task enter queue");

    cx.executor().run_until_parked();
    std::thread::sleep(Duration::from_millis(50));
    cx.executor().run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("escape", cx);
        window.render_frame(cx);
    })
    .expect("dismiss add task after submit settles");

    cx.executor().advance_clock(Duration::from_millis(220));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("add-task-dialog").is_none());
        press_mod(window, "q", cx);
        window.render_frame(cx);
    })
    .expect("dispatch cmd-q");

    cx.executor().advance_clock(Duration::from_millis(60));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("confirm-quit-dialog").is_some());
        window.click("quit-cancel", cx);
        window.render_frame(cx);
    })
    .expect("cancel confirm quit");

    cx.executor().advance_clock(Duration::from_millis(220));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("confirm-quit-dialog").is_none());
    })
    .expect("quit dialog dismissed");
}

fn wait_for_toast(
    cx: &mut TestAppContext,
    handle: gpui_kit::AnyWindowHandle,
    after_seq: u64,
) -> LastToast {
    for _ in 0..200 {
        cx.executor().run_until_parked();
        let ready = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                let next = cx
                    .try_global::<LastToast>()
                    .filter(|t| t.seq > after_seq)
                    .cloned();
                next.filter(|_| !window.notifications(cx).is_empty())
            })
            .ok()
            .flatten();
        if let Some(toast) = ready {
            return toast;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    LastToast {
        seq: after_seq,
        kind: ToastKind::Error,
        message: "timed out waiting for toast".into(),
    }
}

fn wait_for_restart_requests(cx: &mut TestAppContext, expected: usize) -> usize {
    for _ in 0..40 {
        cx.executor().run_until_parked();
        let count = cx.read(|cx| {
            cx.try_global::<WindowRegistry>()
                .map_or(0, |r| r.restart_requests)
        });
        if count >= expected {
            return count;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    cx.read(|cx| {
        cx.try_global::<WindowRegistry>()
            .map_or(0, |r| r.restart_requests)
    })
}

fn assert_no_restart_requests(cx: &mut TestAppContext) {
    for _ in 0..8 {
        cx.executor().run_until_parked();
        std::thread::sleep(Duration::from_millis(25));
    }
    cx.executor().run_until_parked();
    let count = cx.read(|cx| {
        cx.try_global::<WindowRegistry>()
            .map_or(0, |r| r.restart_requests)
    });
    assert_eq!(count, 0);
}

fn tall_window_opts() -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            size(px(1100.), px(4800.)),
        ))),
        ..Default::default()
    }
}

#[gpui_kit::test]
fn actions_push_toast_notifications(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    let handle =
        open_workspace(cx, &core, ShellBus::new(), tall_window_opts()).expect("open window");
    let t = core.i18n();

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("nav-about", cx);
        window.render_frame(cx);
        window.click("about-copy-info", cx);
        window.render_frame(cx);
        assert!(!window.notifications(cx).is_empty());
        let last = cx.global::<LastToast>();
        assert_eq!(last.kind, ToastKind::Success);
        assert_eq!(last.message.as_ref(), t.t("about.copied"));

        window.press("escape", cx);
        window.render_frame(cx);
    })
    .expect("about copy toast");

    cx.executor().advance_clock(Duration::from_millis(220));
    let prev2 = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-preferences", cx);
            window.render_frame(cx);
            window.click("pref-tab-advanced", cx);
            window.render_frame(cx);
            let prev = cx.global::<LastToast>().seq;
            window.click("copy-rpc-url", cx);
            window.render_frame(cx);
            let last = cx.global::<LastToast>();
            let prev2 = last.seq;
            assert!(prev2 > prev);
            assert_eq!(last.kind, ToastKind::Success);
            assert_eq!(last.message.as_ref(), t.t("share.copied"));

            window.click("pref-field-UserAgent", cx);
            window.render_frame(cx);
            press_mod(window, "a", cx);
            window.input("RisukoTestAgent/1.0", cx);
            window.render_frame(cx);

            window.click("pref-save-all", cx);
            prev2
        })
        .expect("preferences toasts");
    let save_toast = wait_for_toast(cx, handle, prev2);
    assert_eq!(save_toast.kind, ToastKind::Success);
    assert_eq!(
        save_toast.message.as_ref(),
        t.t("preferences.save-success-message")
    );
    let saved = core.get_config().expect("saved config");
    assert_eq!(
        saved.get("user-agent").and_then(serde_json::Value::as_str),
        Some("RisukoTestAgent/1.0")
    );
}

#[gpui_kit::test]
fn preference_restart_engine_vs_app_relaunch(cx: &mut TestAppContext) {
    struct StopEngineOnDrop(Arc<RisukoCore>);
    impl Drop for StopEngineOnDrop {
        fn drop(&mut self) {
            let c = self.0.clone();
            self.0.runtime_handle().block_on(async move {
                let _ = c.stop_engine().await;
            });
        }
    }

    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    let _stop_guard = StopEngineOnDrop(core.clone());
    let handle =
        open_workspace(cx, &core, ShellBus::new(), tall_window_opts()).expect("open window");
    let t = core.i18n();

    let before_live = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-preferences", cx);
            window.render_frame(cx);
            window.click("pref-tab-advanced", cx);
            window.render_frame(cx);
            let prev = cx.try_global::<LastToast>().map_or(0, |t| t.seq);
            window.click("sw-doh-enable", cx);
            prev
        })
        .expect("toggle live pref");
    let live_toast = wait_for_toast(cx, handle, before_live);
    assert_eq!(live_toast.kind, ToastKind::Success, "toast: {live_toast:?}");
    assert_eq!(
        live_toast.message.as_ref(),
        t.t("preferences.save-success-message")
    );
    assert_no_restart_requests(cx);

    cx.update_window(handle, |_, window, cx| {
        window.click("sw-ed2k-kad", cx);
    })
    .expect("toggle engine startup-only pref");
    let engine_toast = wait_for_toast(cx, handle, live_toast.seq);
    assert_eq!(
        engine_toast.kind,
        ToastKind::Success,
        "toast: {engine_toast:?}"
    );
    assert_eq!(
        engine_toast.message.as_ref(),
        t.t("app.mobile.engine-restarted")
    );
    assert_no_restart_requests(cx);

    cx.update_window(handle, |_, window, cx| {
        window.click("pref-log-level-debug", cx);
    })
    .expect("change app-restart pref");
    let app_toast = wait_for_toast(cx, handle, engine_toast.seq);
    assert_eq!(app_toast.kind, ToastKind::Info, "toast: {app_toast:?}");
    assert_eq!(app_toast.message.as_ref(), t.t("app.update-relaunching"));
    assert_eq!(wait_for_restart_requests(cx, 1), 1);
}
