use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use gpui_kit::base::LayoutDirection;
use gpui_kit::component::theme::Theme;
use gpui_kit::component::WindowExt as _;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    point, px, rgb, size, AppContext as _, Bounds, ClipboardItem, ScrollDelta, SharedString,
    TestAppContext, WindowAppearance, WindowBounds, WindowOptions,
};
use risuko_core::i18n::I18n;
use risuko_core::paths::AppPaths;
use risuko_core::theme::{
    ActiveColorScheme, BuiltInColorScheme, ColorRole, CustomColorScheme, DarkColorScheme,
    LightColorScheme,
};
use risuko_core::RisukoCore;
use risuko_desktop::shell::windows::WindowRegistry;
use risuko_desktop::shell::ShellBus;
use risuko_desktop::ui::clip_prompt_view::ClipPromptView;
use risuko_desktop::ui::flyout_view::FlyoutView;
use risuko_desktop::ui::sidebar_intent::{SidebarIntent, SidebarLayout};
use risuko_desktop::ui::theme::{apply_risuko_theme, RisukoPalette};
use risuko_desktop::ui::toast::{LastToast, ToastKind};
use risuko_desktop::ui::workspace_view::WorkspaceView;
use serde_json::json;

static GLOBAL_ENGINE_TEST_LOCK: Mutex<()> = Mutex::new(());

struct TestCoreGuard {
    _lock: MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
}

fn temp_core(accept_legal: bool) -> Result<(TestCoreGuard, Arc<RisukoCore>), String> {
    temp_core_with_stats(accept_legal, None)
}

fn temp_core_with_stats(
    accept_legal: bool,
    stats: Option<serde_json::Value>,
) -> Result<(TestCoreGuard, Arc<RisukoCore>), String> {
    let lock = GLOBAL_ENGINE_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
    if let Some(stats) = stats {
        let data = dir.path().join("data");
        fs::create_dir_all(&data).map_err(|e| format!("data dir: {e}"))?;
        fs::write(data.join("download_history_stats"), stats.to_string())
            .map_err(|e| format!("seed stats: {e}"))?;
    }
    let paths = AppPaths::with_root(dir.path().to_path_buf());
    let core = RisukoCore::boot_with_paths(paths, false).map_err(|e| format!("boot core: {e}"))?;
    let port = risuko_util::free_test_port().map_err(|e| format!("free port: {e}"))?;
    let patch = if accept_legal {
        json!({ "legal-accepted": true, "rpc-listen-port": port })
    } else {
        json!({ "rpc-listen-port": port })
    };
    let c = core.clone();
    core.runtime_handle().block_on(async move {
        let _ = c.save_preference(patch, true).await;
    });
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
        risuko_desktop::shell::app_menu::install_app_menus_and_keys(cx, &core.i18n(), false);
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

fn sidebar_toggle_case(cx: &mut TestAppContext) -> Step<()> {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true)?;
    let handle = open_workspace(cx, &core, ShellBus::new(), tall_window_opts())?;
    cx.update(|cx| cx.set_reduce_motion(false));
    let saved = |core: &RisukoCore, collapsed: bool| {
        core.get_config()
            .ok()
            .and_then(|c| c.get("sidebar-collapsed")?.as_bool())
            == Some(collapsed)
    };
    let mut rig = DetailRig { cx, handle };
    let open = rig.bounds("sidebar")?;
    let row = rig.bounds("filter-all")?;
    assert_eq!(f32::from(open.size.width), 240.);

    rig.cx.run_until_parked();
    let start = rig
        .cx
        .update(|cx| cx.try_global::<LastToast>().map_or(0, |t| t.seq));
    rig.click("sidebar-toggle")?;
    let mut widths = vec![f32::from(rig.bounds("sidebar")?.size.width)];
    for _ in 0..3 {
        rig.advance(50);
        widths.push(f32::from(rig.bounds("sidebar")?.size.width));
    }
    assert!(widths.windows(2).all(|w| w[1] < w[0]), "{widths:?}");
    rig.advance(100);
    let rail = rig.bounds("sidebar")?;
    let rail_row = rig.bounds("filter-all")?;
    let toggle = rig.bounds("sidebar-toggle")?;
    assert_eq!(f32::from(rail.size.width), 64.);
    assert_eq!(rail_row.top(), row.top(), "rows keep their height");
    assert!(
        (f32::from(toggle.center().x) - f32::from(rail_row.center().x)).abs() < 0.6,
        "toggle sits over the icons: {toggle:?} vs {rail_row:?}"
    );
    assert!(wait_until_window(rig.cx, handle, &|_| saved(&core, true)));
    let collapsed = wait_for_toast(rig.cx, handle, start);
    assert_eq!(collapsed.kind, ToastKind::Success, "{}", collapsed.message);

    rig.click("sidebar-toggle")?;
    rig.advance(250);
    assert!(near(rig.bounds("sidebar")?, open));
    assert!(near(rig.bounds("filter-all")?, row));
    assert!(wait_until_window(rig.cx, handle, &|_| saved(&core, false)));
    assert!(near(rig.bounds("sidebar")?, open), "the save keeps it open");
    let opened = wait_for_toast(rig.cx, handle, collapsed.seq);
    assert_eq!(opened.kind, ToastKind::Success, "{}", opened.message);

    rig.cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("sidebar-toggle".to_string(), cx);
            window.render_frame(cx);
            window.click("sidebar-toggle".to_string(), cx);
        })
        .map_err(|e| e.to_string())?;
    let settled = wait_for_toast(rig.cx, handle, opened.seq);
    assert_eq!(settled.kind, ToastKind::Success, "{}", settled.message);
    assert!(saved(&core, false), "the last click is the one kept");
    rig.advance(250);
    assert!(near(rig.bounds("sidebar")?, open));
    Ok(())
}

fn sidebar_order_case(cx: &mut TestAppContext) -> Step<()> {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true)?;
    let handle = open_workspace(cx, &core, ShellBus::new(), tall_window_opts())?;
    let saved = |core: &RisukoCore, collapsed: bool| {
        core.get_config()
            .ok()
            .and_then(|c| c.get("sidebar-collapsed")?.as_bool())
            == Some(collapsed)
    };
    cx.run_until_parked();
    let start = cx.update(|cx| cx.try_global::<LastToast>().map_or(0, |t| t.seq));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("nav-preferences", cx);
        window.render_frame(cx);
        window.render_frame(cx);
        window.click("pref-tab-appearance", cx);
        window.render_frame(cx);
        assert!(window.try_find("sw-sidebar-collapsed").is_some());
        window.click("sidebar-toggle", cx);
        window.render_frame(cx);
        window.click("sidebar-toggle", cx);
        window.render_frame(cx);
        window.click("sw-sidebar-collapsed", cx);
    })
    .map_err(|e| e.to_string())?;
    let switched = wait_for_toast(cx, handle, start);
    assert_eq!(switched.kind, ToastKind::Success, "{}", switched.message);
    assert!(sidebar_writer_rests(cx));
    assert!(saved(&core, true), "the switch came last and is kept");
    let rail = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("sidebar").map(|found| found.bounds())
        })
        .map_err(|e| e.to_string())?
        .ok_or("no sidebar")?;
    assert_eq!(f32::from(rail.size.width), 64.);

    cx.update_window(handle, |_, window, cx| {
        window.click("sidebar-toggle", cx);
        window.render_frame(cx);
        window.click("sidebar-toggle", cx);
        window.remove_window();
    })
    .map_err(|e| e.to_string())?;
    assert!(sidebar_writer_rests(cx));
    assert!(
        saved(&core, true),
        "the last click is stored though its window closed"
    );
    Ok(())
}

#[gpui_kit::test]
fn the_sidebar_choice_made_last_is_the_one_stored(cx: &mut TestAppContext) {
    sidebar_order_case(cx).expect("order the sidebar choices");
}

fn sidebar_reopen_case(cx: &mut TestAppContext) -> Step<()> {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true)?;
    let intent = cx.update(|cx| cx.default_global::<SidebarIntent>().clone());
    assert!(
        intent.want(SidebarLayout::Collapsed),
        "a window that has since closed asked for this"
    );
    let handle = open_workspace(cx, &core, ShellBus::new(), tall_window_opts())?;
    let width = |cx: &mut TestAppContext| -> Step<f32> {
        let rail = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.try_find("sidebar").map(|found| found.bounds())
            })
            .map_err(|e| e.to_string())?
            .ok_or("no sidebar")?;
        Ok(f32::from(rail.size.width))
    };
    assert_eq!(width(cx)?, 64., "the choice on its way is the one shown");

    cx.run_until_parked();
    let start = cx.update(|cx| cx.try_global::<LastToast>().map_or(0, |t| t.seq));
    let failing = |_| std::future::ready(Err("disk full".to_string()));
    let mut save = std::pin::pin!(intent.write(failing));
    let mut polling = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(std::future::Future::poll(save.as_mut(), &mut polling).is_ready());
    let failed = wait_for_toast(cx, handle, start);
    assert_eq!(failed.kind, ToastKind::Error, "{}", failed.message);
    assert_eq!(failed.message, "disk full");
    assert_eq!(width(cx)?, 240., "back to the layout that stayed stored");
    Ok(())
}

#[gpui_kit::test]
fn a_window_opened_during_a_sidebar_save_hears_that_it_failed(cx: &mut TestAppContext) {
    sidebar_reopen_case(cx).expect("reopen during a sidebar save");
}

fn sidebar_writer_rests(cx: &mut TestAppContext) -> bool {
    for _ in 0..400 {
        cx.executor().run_until_parked();
        let idle = cx.update(|cx| {
            cx.try_global::<SidebarIntent>()
                .is_none_or(SidebarIntent::is_idle)
        });
        if idle {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

#[gpui_kit::test]
fn sidebar_toggle_collapses_to_icons_and_is_remembered(cx: &mut TestAppContext) {
    sidebar_toggle_case(cx).expect("toggle the sidebar");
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
        assert!(window.try_find("pref-select-language").is_some());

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
        risuko_desktop::shell::app_menu::install_app_menus_and_keys(cx, &core.i18n(), false);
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
        window.scroll(
            "preferences-scroll",
            gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-240.))),
            cx,
        );
        window.render_frame(cx);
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

    assert!(press_escape_until_add_task_closes(cx, handle));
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

fn press_escape_until_add_task_closes(
    cx: &mut TestAppContext,
    handle: gpui_kit::AnyWindowHandle,
) -> bool {
    for _ in 0..200 {
        cx.executor().run_until_parked();
        let pressed = cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("escape", cx);
            window.render_frame(cx);
        });
        if pressed.is_err() {
            return false;
        }
        cx.executor().advance_clock(Duration::from_millis(220));
        let closed = cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("add-task-dialog").is_none()
        });
        if closed.unwrap_or(false) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

fn sized_window_opts(height: f32) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            size(px(1024.), px(height)),
        ))),
        ..Default::default()
    }
}

#[gpui_kit::test]
fn add_task_body_scrolls_instead_of_spilling_under_footer(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    let handle =
        open_workspace(cx, &core, ShellBus::new(), sized_window_opts(768.)).expect("open window");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("sidebar-add-task", cx);
        window.render_frame(cx);
        cx.write_to_clipboard(ClipboardItem::new_string(
            "https://example.com/large.zip".to_string(),
        ));
        press_mod(window, "v", cx);
    })
    .expect("paste link");
    cx.executor().run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("add-queued-item-0").is_some());
        let footer_top = window.find("add-submit-btn").bounds().top();
        let dir = window.find("add-task-dir-hist-btn");
        assert!(
            !dir.visible() || dir.bounds().bottom() <= footer_top,
            "{dir:?}"
        );

        window.scroll(
            "add-pick-files",
            ScrollDelta::Pixels(point(px(0.), px(-400.))),
            cx,
        );
        window.render_frame(cx);
        let dir = window.find("add-task-dir-hist-btn");
        assert!(
            dir.visible() && dir.bounds().bottom() <= footer_top,
            "{dir:?}"
        );
    })
    .expect("add task body scrolls");
}

#[gpui_kit::test]
fn create_torrent_body_scrolls_instead_of_spilling_under_footer(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    let handle =
        open_workspace(cx, &core, ShellBus::new(), sized_window_opts(480.)).expect("open window");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("sidebar-add-task", cx);
        window.render_frame(cx);
        window.click("add-open-create-torrent", cx);
        window.render_frame(cx);
        let footer_top = window.find("ctor-submit").bounds().top();
        let seed = window.find("ctor-seed");
        assert!(
            !seed.visible() || seed.bounds().bottom() <= footer_top,
            "{seed:?}"
        );

        window.scroll(
            "ctor-pick-file",
            ScrollDelta::Pixels(point(px(0.), px(-400.))),
            cx,
        );
        window.render_frame(cx);
        let seed = window.find("ctor-seed");
        assert!(
            seed.visible() && seed.bounds().bottom() <= footer_top,
            "{seed:?}"
        );
    })
    .expect("create torrent body scrolls");
}

fn wait_for_toast(
    cx: &mut TestAppContext,
    handle: gpui_kit::AnyWindowHandle,
    after_seq: u64,
) -> LastToast {
    for _ in 0..800 {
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

fn wait_for_saved(
    cx: &mut TestAppContext,
    handle: gpui_kit::AnyWindowHandle,
    core: &RisukoCore,
    after_seq: u64,
) -> LastToast {
    let saved = core.i18n().t("preferences.save-success-message");
    let mut seen = after_seq;
    loop {
        let toast = wait_for_toast(cx, handle, seen);
        if toast.seq == seen || toast.message.as_ref() == saved.as_str() {
            return toast;
        }
        seen = toast.seq;
    }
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
            size(px(1100.), px(7200.)),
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
fn seeding_preferences_preserve_inactive_limits(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    core.runtime_handle()
        .block_on(core.save_preference(
            json!({ "seed-ratio": 2.5, "seed-time": 45, "clipboard-watch-notice-seen": true }),
            true,
        ))
        .expect("save initial limits");
    let handle =
        open_workspace(cx, &core, ShellBus::new(), tall_window_opts()).expect("open window");

    let before_save = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-preferences", cx);
            window.render_frame(cx);
            window.click("pref-tab-advanced", cx);
            window.render_frame(cx);
            window.click("pref-search-box", cx);
            window.input("seed ratio", cx);
            window.render_frame(cx);
            window.click("pref-hit-0", cx);
            window.render_frame(cx);
            assert!(window.try_find("cb-keep-seeding").is_none());
            assert!(window.try_find("pref-seeding-limits").is_none());
            window.click("sw-enable-seeding", cx);
            window.render_frame(cx);
            assert!(window.try_find("pref-seeding-limits").is_some());
            window.click("cb-keep-seeding", cx);
            window.render_frame(cx);
            assert!(window.try_find("pref-seeding-limits").is_none());
            window.click("sw-enable-seeding", cx);
            window.render_frame(cx);
            assert!(window.try_find("cb-keep-seeding").is_none());
            window.click("sw-enable-seeding", cx);
            window.render_frame(cx);
            assert!(window.try_find("cb-keep-seeding").is_some());
            assert!(window.try_find("pref-seeding-limits").is_none());
            let prev = cx.try_global::<LastToast>().map_or(0, |t| t.seq);
            window.click("pref-save-all", cx);
            prev
        })
        .expect("search, toggle and save seeding preferences");
    assert_eq!(
        wait_for_toast(cx, handle, before_save).kind,
        ToastKind::Success
    );
    let cfg = core.get_config().expect("saved config");
    assert_eq!(cfg["enable-seeding"], true);
    assert_eq!(cfg["keep-seeding"], true);
    assert_eq!(cfg["seed-ratio"], 2.5);
    assert_eq!(cfg["seed-time"], 45);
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
    {
        let c = core.clone();
        core.runtime_handle().block_on(async move {
            let _ = c
                .save_preference(json!({ "clipboard-watch-notice-seen": true }), true)
                .await;
        });
    }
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
            window.render_frame(cx);
            window.click("pref-save-all", cx);
            prev
        })
        .expect("toggle live pref");
    let live_toast = wait_for_toast(cx, handle, before_live);
    assert_eq!(live_toast.kind, ToastKind::Success, "toast: {live_toast:?}");
    assert_eq!(
        live_toast.message.as_ref(),
        t.t("preferences.save-success-message")
    );
    assert_eq!(
        core.get_config()
            .expect("cfg")
            .get("doh-enable")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    assert_no_restart_requests(cx);

    cx.update_window(handle, |_, window, cx| {
        window.click("sw-ed2k-kad", cx);
        window.render_frame(cx);
        window.click("pref-save-all", cx);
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
        t.t("preferences.save-success-message")
    );
    assert_eq!(
        core.get_config()
            .expect("cfg")
            .get("ed2k-enable-kad")
            .and_then(serde_json::Value::as_bool),
        Some(false)
    );
    assert_no_restart_requests(cx);

    cx.update_window(handle, |_, window, cx| {
        window.within("pref-select-log-level").click("input", cx);
        window.press("down", cx);
        window.press("down", cx);
        window.press("enter", cx);
    })
    .expect("select debug log level");
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("pref-save-all", cx);
    })
    .expect("save app-restart pref");
    let app_toast = wait_for_toast(cx, handle, engine_toast.seq);
    assert_eq!(app_toast.kind, ToastKind::Success, "toast: {app_toast:?}");
    assert_eq!(
        app_toast.message.as_ref(),
        t.t("preferences.save-success-message")
    );
    assert_eq!(
        core.get_config()
            .expect("cfg")
            .get("log-level")
            .and_then(serde_json::Value::as_str),
        Some("debug")
    );
    assert_no_restart_requests(cx);
}

#[gpui_kit::test]
fn preferences_unsaved_guard_discard_usenet_cleanup_and_search(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    let handle =
        open_workspace(cx, &core, ShellBus::new(), tall_window_opts()).expect("open window");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("nav-preferences", cx);
        window.render_frame(cx);

        window.click("cb-auto-retry", cx);
        window.render_frame(cx);
        window.click("pref-tab-appearance", cx);
        window.render_frame(cx);
        assert!(
            window.try_find("pref-unsaved-modal").is_some(),
            "leaving dirty Basic tab must prompt unsaved confirmation"
        );

        window.click("pref-unsaved-modal-cancel", cx);
        window.render_frame(cx);
        assert!(window.try_find("pref-unsaved-modal").is_none());
        assert!(window.try_find("cb-auto-retry").is_some());

        window.click("pref-discard-all", cx);
        window.render_frame(cx);
        window.click("pref-tab-appearance", cx);
        window.render_frame(cx);
        assert!(window.try_find("pref-unsaved-modal").is_none());
        assert!(window.try_find("theme-card-auto").is_some());

        window.click("pref-tab-usenet", cx);
        window.render_frame(cx);
        assert!(window.try_find("pref-select-usenet-cleanup").is_some());
        window
            .within("pref-select-usenet-cleanup")
            .click("input", cx);
        window.press("down", cx);
        window.press("enter", cx);
    })
    .expect("guard, discard, and usenet cleanup interactions");

    cx.run_until_parked();
    let before_toast = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            cx.try_global::<LastToast>().map_or(0, |t| t.seq)
        })
        .expect("check toast seq");
    if before_toast == 0 {
        let _ = wait_for_toast(cx, handle, 0);
    }
    assert_eq!(
        core.get_config()
            .expect("cfg")
            .get("usenet-cleanup-mode")
            .and_then(serde_json::Value::as_str),
        Some("delete-par2"),
        "usenet cleanup mode must persist exact pre-GPUI delete-par2 value"
    );

    cx.update_window(handle, |_, window, cx| {
        window.click("pref-search-box", cx);
        window.input("proxy", cx);
        window.render_frame(cx);
        assert!(
            window.try_find("pref-hit-0").is_some(),
            "searching proxy must display search results"
        );
        window.click("pref-hit-0", cx);
        window.render_frame(cx);
        assert!(
            window.try_find("cb-http-proxy").is_some(),
            "clicking proxy search hit must jump to Advanced tab"
        );
    })
    .expect("preferences search and jump");
}

#[gpui_kit::test]
fn secondary_views_stats_and_share_render_cleanly(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    let handle =
        open_workspace(cx, &core, ShellBus::new(), WindowOptions::default()).expect("open window");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("nav-stats", cx);
        window.render_frame(cx);
        assert!(window.try_find("stats-view").is_some());
        assert!(window.try_find("stats-page-title").is_some());

        window.click("nav-share", cx);
        window.render_frame(cx);
        assert!(window.try_find("share-view").is_some());
        assert!(window.try_find("share-login-btn").is_some());
    })
    .expect("secondary views assertions");
}

#[test]
fn parity_regressions_issue_192_193_and_ms_timestamps() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let ws_src = fs::read_to_string(manifest_dir.join("src/ui/workspace_view.rs"))
        .expect("read workspace_view.rs")
        .replace("\r\n", "\n");
    assert!(
        ws_src.contains("let drag_spacer = div()\n                .flex_1()\n                .h_full()\n                .window_control_area(WindowControlArea::Drag);"),
        "issue #192: drag area must live on sibling spacer separate from min/max/close controls"
    );

    let clip_src = fs::read_to_string(manifest_dir.join("src/ui/clip_prompt_view.rs"))
        .expect("read clip_prompt_view.rs")
        .replace("\r\n", "\n");
    assert!(
        !clip_src.contains(
            "h_flex()\n                    .window_control_area(WindowControlArea::Drag)"
        ),
        "issue #192: clip prompt header must not wrap close button in Drag area"
    );

    for rel in [
        "src/ui/preferences/advanced.rs",
        "src/ui/preferences/advanced_extra.rs",
        "src/ui/preferences/sync.rs",
    ] {
        let src = fs::read_to_string(manifest_dir.join(rel)).expect("read pref source");
        assert!(
            !src.contains("format_local_datetime_with_secs(") || !src.contains("/ 1000)"),
            "{rel} must pass epoch_ms directly to format_local_datetime_with_secs"
        );
    }
    let dt = risuko_core::utils::format::format_local_datetime_with_secs(1_700_000_000_000);
    assert!(dt.starts_with("2023-"), "unexpected ms datetime: {dt}");

    assert_eq!(
        risuko_core::utils::format::format_speed_precision(0, 1),
        "0 KB/s"
    );
}

#[gpui_kit::test]
fn parity_regressions_issue_191_tracker_picker_remote_time_and_sync_url(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    {
        let c = core.clone();
        core.runtime_handle().block_on(async move {
            let _ = c
                .save_preference(json!({ "clipboard-watch-notice-seen": true }), true)
                .await;
        });
    }
    let handle =
        open_workspace(cx, &core, ShellBus::new(), tall_window_opts()).expect("open window");

    let seq1 = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-preferences", cx);
            window.render_frame(cx);

            window.click("cb-remote-time", cx);
            window.render_frame(cx);
            let prev = cx.try_global::<LastToast>().map_or(0, |t| t.seq);
            window.click("pref-save-all", cx);
            prev
        })
        .expect("save use-remote-file-time");
    let t1 = wait_for_toast(cx, handle, seq1);
    assert_eq!(t1.kind, ToastKind::Success);
    assert_eq!(
        core.get_config()
            .expect("cfg")
            .get("use-remote-file-time")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );

    let seq2 = cx
        .update_window(handle, |_, window, cx| {
            window.click("pref-tab-advanced", cx);
            window.render_frame(cx);
            assert!(
                window.try_find("tracker-source-toggle").is_some(),
                "issue #191: tracker multi-picker must be rendered in Advanced preferences"
            );
            window.click("tracker-source-toggle", cx);
            window.render_frame(cx);
            assert!(
                window.try_find("tr-opt-0").is_some(),
                "issue #191: clicking tracker picker must reveal preset options"
            );
            window.click("tr-opt-0", cx);
            window.render_frame(cx);
            let prev = cx.try_global::<LastToast>().map_or(0, |t| t.seq);
            window.click("pref-save-all", cx);
            prev
        })
        .expect("select tracker source and save");
    let t2 = wait_for_toast(cx, handle, seq2);
    assert_eq!(t2.kind, ToastKind::Success);
    let saved_sources = core
        .get_config()
        .expect("cfg")
        .get("tracker-source")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    assert!(
        saved_sources >= 1,
        "issue #191: tracker-source must persist"
    );

    let seq3 = cx
        .update_window(handle, |_, window, cx| {
            window.click("pref-tab-sync", cx);
            window.render_frame(cx);
            let prev = cx.try_global::<LastToast>().map_or(0, |t| t.seq);
            window.click("sync-server-save", cx);
            prev
        })
        .expect("save sync server url");
    let t3 = wait_for_toast(cx, handle, seq3);
    assert_eq!(t3.kind, ToastKind::Success);
    let cfg = core.get_config().expect("cfg");
    assert_eq!(
        cfg.get("cloud-sync-server-url")
            .and_then(serde_json::Value::as_str),
        Some(risuko_core::cloud_auth::DEFAULT_SYNC_SERVER_URL)
    );
    assert!(cfg.get("cloud-sync-server").is_none());
}

fn dialog_height(window: &mut gpui_kit::Window, cx: &mut gpui_kit::App) -> Option<f32> {
    window.render_frame(cx);
    window
        .try_find("add-task-dialog")
        .map(|el| f32::from(el.bounds().size.height))
}

#[gpui_kit::test]
fn parity_ux_fixes_smooth_add_task_height_theme_switcher_and_toggles(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    let handle =
        open_workspace(cx, &core, ShellBus::new(), tall_window_opts()).expect("open window");

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let ctor_src = fs::read_to_string(manifest_dir.join("src/ui/dialogs/create_torrent.rs"))
        .expect("read create_torrent.rs");
    assert!(
        !ctor_src.contains("bg(p.success_soft)"),
        "create torrent header icon must be monochrome"
    );
    let sidebar_src =
        fs::read_to_string(manifest_dir.join("src/ui/sidebar.rs")).expect("read sidebar.rs");
    assert!(
        !sidebar_src.contains(".focus("),
        "sidebar items must not show click focus borders"
    );

    let (links_h, immediate_h) = cx
        .update_window(handle, |_, window, cx| {
            cx.set_reduce_motion(false);
            window.render_frame(cx);
            window.click("sidebar-add-task", cx);
            window.render_frame(cx);
            let links_h = dialog_height(window, cx).expect("links height");
            window.click("add-tab-mirrors", cx);
            let immediate_h = dialog_height(window, cx).expect("immediate height");
            (links_h, immediate_h)
        })
        .expect("measure add task height transition");
    assert!(
        (immediate_h - links_h).abs() < 1.0,
        "add-task dialog height must start animating smoothly from previous height instead of snapping: links={links_h}, immediate={immediate_h}"
    );
    cx.executor().advance_clock(Duration::from_millis(80));
    let mid_h = cx
        .update_window(handle, |_, w, cx| dialog_height(w, cx))
        .expect("measure mid-transition height")
        .expect("mid height");
    cx.executor().advance_clock(Duration::from_millis(200));
    let mirrors_h = cx
        .update_window(handle, |_, w, cx| dialog_height(w, cx))
        .expect("measure settled mirrors height")
        .expect("mirrors height");
    assert!(
        mirrors_h < links_h - 20.0,
        "add-task dialog height must settle to shorter mirrors height: links={links_h}, mirrors={mirrors_h}"
    );
    assert!(
        mid_h < links_h - 5.0 && mid_h > mirrors_h + 1.0,
        "add-task dialog height must interpolate smoothly at 80ms: links={links_h}, mid={mid_h}, mirrors={mirrors_h}"
    );

    cx.update_window(handle, |_, window, cx| {
        cx.set_reduce_motion(true);
        window.press("escape", cx);
        window.render_frame(cx);
        window.click("nav-preferences", cx);
        window.render_frame(cx);
        window.click("pref-tab-appearance", cx);
        window.render_frame(cx);
        let auto_bounds = window
            .try_find("theme-card-auto")
            .expect("theme-card-auto")
            .bounds();
        assert!(
            f32::from(auto_bounds.size.width) <= 104.0,
            "theme switcher options must match compact 88px pre-GPUI preview width, got {:?}",
            auto_bounds.size
        );
        window.click("theme-card-dark", cx);
        window.render_frame(cx);
        window.click("sw-sidebar-collapsed", cx);
        window.render_frame(cx);
    })
    .expect("test appearance theme switcher and checkbox");
    for _ in 0..400 {
        cx.run_until_parked();
        let cfg = core.get_config().expect("cfg");
        if cfg.get("theme").and_then(serde_json::Value::as_str) == Some("dark")
            && cfg
                .get("sidebar-collapsed")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let cfg = core.get_config().expect("cfg");
    assert_eq!(
        cfg.get("theme").and_then(serde_json::Value::as_str),
        Some("dark")
    );
    assert_eq!(
        cfg.get("sidebar-collapsed")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
}

fn find_bounds(window: &gpui_kit::Window, id: &str) -> Option<Bounds<gpui_kit::Pixels>> {
    window.try_find(id.to_string()).map(|el| el.bounds())
}

#[gpui_kit::test]
fn ux_parity_round_2_add_task_modals_and_toasts(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    let handle =
        open_workspace(cx, &core, ShellBus::new(), tall_window_opts()).expect("open window");

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let about_src =
        fs::read_to_string(manifest_dir.join("src/ui/dialogs/about.rs")).expect("read about.rs");
    assert!(
        !about_src.contains("0xa78bfa") && !about_src.contains("render_about_hero_bg"),
        "about dialog must not paint background glow"
    );
    let appearance_src = fs::read_to_string(manifest_dir.join("src/ui/preferences/appearance.rs"))
        .expect("read appearance.rs");
    assert!(
        appearance_src.contains("PreviewCorners"),
        "theme preview shells must round inner corners to match outer rounded border"
    );

    cx.update_window(handle, |_, window, cx| {
        cx.set_reduce_motion(false);
        window.render_frame(cx);
        window.click("sidebar-add-task", cx);
        window.render_frame(cx);
        window.render_frame(cx);

        let dlg_w = f32::from(
            find_bounds(window, "add-task-dialog")
                .expect("dlg")
                .size
                .width,
        );
        let urls_w = f32::from(
            find_bounds(window, "add-task-urls")
                .expect("urls")
                .size
                .width,
        );
        let empty_w = f32::from(
            find_bounds(window, "add-queue-empty")
                .expect("empty")
                .size
                .width,
        );
        assert!((540.0..=590.0).contains(&dlg_w), "dialog width={dlg_w}");
        assert!(urls_w >= dlg_w - 44.0, "urls={urls_w} vs dialog={dlg_w}");
        assert!(empty_w >= dlg_w - 44.0, "empty={empty_w} vs dialog={dlg_w}");

        window.click("add-tab-mirrors", cx);
        window.render_frame(cx);
    })
    .expect("check add-task links width");

    cx.executor().advance_clock(Duration::from_millis(260));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let mirrors_w = f32::from(
            find_bounds(window, "add-task-mirrors")
                .expect("mirrors")
                .size
                .width,
        );
        assert!(mirrors_w >= 520.0, "mirrors width={mirrors_w}");

        cx.set_reduce_motion(true);
        window.click_at("workspace-modal-backdrop", point(px(12.), px(12.)), cx);
        window.render_frame(cx);
        window.render_frame(cx);
        assert!(window.try_find("add-task-dialog").is_none());
    })
    .expect("check mirrors width and outside click");

    let toast_seq = cx
        .update_window(handle, |_, window, cx| {
            window.click("nav-about", cx);
            window.render_frame(cx);
            assert!(window.try_find("about-dialog").is_some());
            window.click("about-copy-info", cx);
            window.render_frame(cx);
            let seq = cx.try_global::<LastToast>().map_or(0, |t| t.seq);
            let icon_b = find_bounds(window, &format!("toast-icon-{seq}")).expect("toast icon");
            let text_b = find_bounds(window, &format!("toast-text-{seq}")).expect("toast text");
            let dy = (f32::from(icon_b.center().y) - f32::from(text_b.center().y)).abs();
            assert!(dy <= 3.0 && icon_b.right() <= text_b.left());

            window.click_at("workspace-modal-backdrop", point(px(12.), px(12.)), cx);
            window.render_frame(cx);
            window.render_frame(cx);
            assert!(window.try_find("about-dialog").is_none());
            seq
        })
        .expect("check toast alignment and about outside click");
    assert!(toast_seq > 0);
}

#[gpui_kit::test]
fn ux_parity_round_2_preferences_layout_and_stats(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    let handle =
        open_workspace(cx, &core, ShellBus::new(), tall_window_opts()).expect("open window");

    cx.update_window(handle, |_, window, cx| {
        window.click("nav-preferences", cx);
        window.render_frame(cx);
        window.render_frame(cx);

        let browse_h = f32::from(
            find_bounds(window, "pref-pick-dir")
                .expect("browse")
                .size
                .height,
        );
        assert!((browse_h - 34.0).abs() <= 1.0, "browse_h={browse_h}");

        let ul_w = f32::from(
            find_bounds(window, "pref-ul-limit-box")
                .expect("ul")
                .size
                .width,
        );
        let dl_w = f32::from(
            find_bounds(window, "pref-dl-limit-box")
                .expect("dl")
                .size
                .width,
        );
        assert!(
            ul_w >= 150.0 && dl_w >= 150.0 && (ul_w - dl_w).abs() <= 2.0,
            "ul={ul_w}, dl={dl_w}"
        );

        window.click("cb-open-at-login", cx);
        window.render_frame(cx);
        window.click("pref-tab-appearance", cx);
        window.render_frame(cx);
        assert!(window.try_find("pref-unsaved-modal").is_some());
        window.click_at("pref-modal-backdrop", point(px(12.), px(12.)), cx);
        window.render_frame(cx);
        assert!(window.try_find("pref-unsaved-modal").is_none());
        window.click("pref-discard-all", cx);
        window.render_frame(cx);

        window.click("pref-tab-appearance", cx);
        window.render_frame(cx);
        let sel_b = find_bounds(window, "pref-font-select").expect("font select");
        let sample_b = find_bounds(window, "pref-font-sample").expect("font sample");
        assert!(
            (f32::from(sel_b.center().y) - f32::from(sample_b.center().y)).abs() <= 2.0
                && sel_b.right() < sample_b.left(),
            "sel={sel_b:?}, sample={sample_b:?}"
        );

        let cb_b = find_bounds(window, "sw-sidebar-collapsed").expect("checkbox");
        let tab_b = find_bounds(window, "pref-tab-basic").expect("tab");
        assert!(
            f32::from(cb_b.origin.x) >= f32::from(tab_b.origin.x) + 40.0,
            "cb={cb_b:?}, tab={tab_b:?}"
        );

        window.click("pref-tab-advanced", cx);
        window.render_frame(cx);
        let peers_b = find_bounds(window, "pref-bt-max-peers").expect("peers");
        let out_b = find_bounds(window, "pref-bt-max-outstanding").expect("outstanding");
        assert!(
            (f32::from(peers_b.origin.y) - f32::from(out_b.origin.y)).abs() <= 1.5,
            "peers={peers_b:?}, out={out_b:?}"
        );

        window.click("nav-stats", cx);
        window.render_frame(cx);
        assert!(window.try_find("stats-page-title").is_some());
        let kpi_b = find_bounds(window, "stats-kpi-strip").expect("kpi strip");
        assert!(f32::from(kpi_b.size.width) >= 600.0 && f32::from(kpi_b.size.height) >= 60.0);
        assert!(window.try_find("stats-protocol-card").is_some());
    })
    .expect("check preferences and stats layout");
}

fn default_size_window_opts() -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            size(px(1024.), px(768.)),
        ))),
        ..Default::default()
    }
}

#[gpui_kit::test]
fn stats_page_fits_the_default_window_with_equal_bottom_cards(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs()
        / 60
        * 60;
    let protocols: serde_json::Map<String, serde_json::Value> = [
        "http", "torrent", "usenet", "media", "ftp", "ed2k", "gnutella",
    ]
    .iter()
    .map(|name| {
        let sample = json!({
            "downloadSum": 8_000_000, "uploadSum": 1_000_000,
            "samples": 1, "receivedBytes": 480_000_000,
        });
        ((*name).to_string(), sample)
    })
    .collect();
    let mut speed = serde_json::Map::new();
    for ago in [60, 120, 86_400] {
        speed.insert(
            (now - ago).to_string(),
            json!({ "month": "2026-12", "protocols": protocols }),
        );
    }
    let stats = json!({
        "data": { "version": 2, "baselines": {}, "monthly": {}, "speed": speed }
    });
    let (_tmp, core) = temp_core_with_stats(true, Some(stats)).expect("temp core");
    let handle = open_workspace(cx, &core, ShellBus::new(), default_size_window_opts())
        .expect("open window");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("nav-stats", cx);
    })
    .expect("open stats");
    let mut loaded = false;
    for _ in 0..200 {
        cx.run_until_parked();
        loaded = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.try_find("stats-speed-stage").is_some()
            })
            .expect("render stats");
        if loaded {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(loaded, "seeded stats must reach the speed chart");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let received = find_bounds(window, "stats-received-half").expect("received card");
        let protocol = find_bounds(window, "stats-protocol-card").expect("protocol card");
        assert!(
            (f32::from(received.top()) - f32::from(protocol.top())).abs() <= 1.0
                && (f32::from(received.bottom()) - f32::from(protocol.bottom())).abs() <= 1.0,
            "received={received:?}, protocol={protocol:?}"
        );
        assert!(
            protocol.bottom() <= window.viewport_size().height,
            "protocol={protocol:?}"
        );
    })
    .expect("check stats layout");
}

#[gpui_kit::test]
fn sync_category_buttons_stay_inside_the_card(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    let c = core.clone();
    core.runtime_handle().block_on(async move {
        for patch in [
            json!({ "cloud-sync-server-url": "http://127.0.0.1:9" }),
            json!({ "cloud-sync-token": "test" }),
        ] {
            c.save_preference(patch, true).await.expect("save sync");
        }
    });
    let handle = open_workspace(cx, &core, ShellBus::new(), default_size_window_opts())
        .expect("open window");

    cx.update_window(handle, |_, window, cx| {
        window.click("nav-preferences", cx);
        window.render_frame(cx);
        window.click("pref-tab-sync", cx);
        window.render_frame(cx);
        let save = find_bounds(window, "sync-server-save").expect("server save");
        let select = find_bounds(window, "sync-select-all").expect("select all");
        let deselect = find_bounds(window, "sync-deselect-all").expect("deselect all");
        assert!(
            select.right() <= deselect.left() && deselect.right() <= save.right() + px(1.),
            "save={save:?}, select={select:?}, deselect={deselect:?}"
        );
    })
    .expect("check sync layout");
}

#[gpui_kit::test]
fn appearance_refresh_in_background_toggles_and_persists(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    assert_eq!(
        core.get_config()
            .expect("initial cfg")
            .get("refresh-in-background")
            .and_then(serde_json::Value::as_bool),
        Some(false)
    );
    let handle =
        open_workspace(cx, &core, ShellBus::new(), tall_window_opts()).expect("open window");

    let before = cx
        .update_window(handle, |_, window, cx| {
            window.click("nav-preferences", cx);
            window.render_frame(cx);
            window.click("pref-tab-appearance", cx);
            window.render_frame(cx);
            assert!(window.try_find("sw-refresh-in-background").is_some());
            let before = cx.try_global::<LastToast>().map_or(0, |t| t.seq);
            window.click("sw-refresh-in-background", cx);
            window.render_frame(cx);
            before
        })
        .expect("enable refresh-in-background");
    // The switch shows the saved value, so a second click before the save lands would repeat the first
    let enabled = wait_for_saved(cx, handle, &core, before);
    assert_eq!(
        core.get_config()
            .expect("enabled cfg")
            .get("refresh-in-background")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );

    cx.update_window(handle, |_, window, cx| {
        window.click("sw-refresh-in-background", cx);
        window.render_frame(cx);
    })
    .expect("disable refresh-in-background");
    wait_for_saved(cx, handle, &core, enabled.seq);
    assert_eq!(
        core.get_config()
            .expect("disabled cfg")
            .get("refresh-in-background")
            .and_then(serde_json::Value::as_bool),
        Some(false)
    );
}

const LIGHT_SCHEME_TILES: [&str; 7] = [
    "color-scheme-light-default",
    "color-scheme-light-catppuccin-latte",
    "color-scheme-light-tokyo-night-day",
    "color-scheme-light-nord-light",
    "color-scheme-light-gruvbox-light",
    "color-scheme-light-rose-pine-dawn",
    "color-scheme-light-custom",
];

const DARK_SCHEME_TILES: [&str; 10] = [
    "color-scheme-dark-default",
    "color-scheme-dark-oled-dark",
    "color-scheme-dark-catppuccin-mocha",
    "color-scheme-dark-catppuccin-macchiato",
    "color-scheme-dark-catppuccin-frappe",
    "color-scheme-dark-tokyo-night-storm",
    "color-scheme-dark-nord",
    "color-scheme-dark-gruvbox-dark",
    "color-scheme-dark-rose-pine",
    "color-scheme-dark-custom",
];

fn wait_until_app(cx: &mut TestAppContext, cond: &dyn Fn(&gpui_kit::App) -> bool) {
    for _ in 0..200 {
        cx.run_until_parked();
        if cx.read(cond) {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    cx.run_until_parked();
}

fn wait_until_window(
    cx: &mut TestAppContext,
    handle: gpui_kit::AnyWindowHandle,
    cond: &dyn Fn(&gpui_kit::Window) -> bool,
) -> bool {
    for _ in 0..200 {
        cx.executor().run_until_parked();
        let ready = cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            cond(window)
        });
        if ready.unwrap_or(false) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

fn core_cfg_str(core: &RisukoCore, key: &str) -> Option<String> {
    core.get_config()
        .ok()
        .and_then(|c| c.get(key).and_then(|v| v.as_str()).map(str::to_string))
}

fn both_pickers_shown(cx: &mut TestAppContext, handle: gpui_kit::AnyWindowHandle) -> bool {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_tiles_present(window, &LIGHT_SCHEME_TILES, "auto-mode light");
        assert_tiles_present(window, &DARK_SCHEME_TILES, "auto-mode dark");
    })
    .is_ok()
}

fn assert_tiles_present(window: &gpui_kit::Window, tiles: &[&'static str], context: &str) {
    for &tile_id in tiles {
        assert!(
            window.try_find(tile_id).is_some(),
            "missing {context} color scheme tile {tile_id}"
        );
    }
}

fn assert_auto_and_unknown_fallbacks(persisted: &serde_json::Value, cx: &mut TestAppContext) {
    cx.update(|app| {
        apply_risuko_theme(persisted, WindowAppearance::Light, app);
        assert_eq!(
            RisukoPalette::current(app).scheme,
            ActiveColorScheme::Light(LightColorScheme::CatppuccinLatte)
        );
        assert_eq!(Theme::global(app).colors.background, rgb(0xeff1f5).into());

        apply_risuko_theme(persisted, WindowAppearance::Dark, app);
        assert_eq!(
            RisukoPalette::current(app).scheme,
            ActiveColorScheme::Dark(DarkColorScheme::CatppuccinFrappe)
        );
        assert_eq!(Theme::global(app).colors.background, rgb(0x303446).into());

        apply_risuko_theme(
            &json!({ "theme": "light", "color-scheme-light": "unknown-value" }),
            WindowAppearance::Light,
            app,
        );
        assert_eq!(
            RisukoPalette::current(app).scheme,
            ActiveColorScheme::Light(LightColorScheme::Default)
        );
        assert_eq!(Theme::global(app).colors.background, rgb(0xffffff).into());

        apply_risuko_theme(
            &json!({ "theme": "dark", "color-scheme-dark": "unknown-value" }),
            WindowAppearance::Dark,
            app,
        );
        assert_eq!(
            RisukoPalette::current(app).scheme,
            ActiveColorScheme::Dark(DarkColorScheme::Default)
        );
        assert_eq!(Theme::global(app).colors.background, rgb(0x16161d).into());
    });
}

#[gpui_kit::test]
fn appearance_color_scheme_picker_switches_and_persists(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    let handle =
        open_workspace(cx, &core, ShellBus::new(), tall_window_opts()).expect("open window");

    cx.update_window(handle, |_, window, cx| {
        window.click("nav-preferences", cx);
        window.render_frame(cx);
        window.click("pref-tab-appearance", cx);
        window.render_frame(cx);
        assert_tiles_present(window, &LIGHT_SCHEME_TILES, "auto-mode light");
        assert_tiles_present(window, &DARK_SCHEME_TILES, "auto-mode dark");
        window.click("theme-card-light", cx);
        window.render_frame(cx);
    })
    .expect("open appearance tab in auto mode and switch to light");
    assert!(wait_until_window(cx, handle, &|w| {
        core_cfg_str(&core, "theme").as_deref() == Some("light")
            && w.try_find("color-scheme-dark-catppuccin-mocha").is_none()
    }));

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_tiles_present(window, &LIGHT_SCHEME_TILES, "light-mode");
        assert!(window
            .try_find("color-scheme-dark-catppuccin-mocha")
            .is_none());
        window.click("color-scheme-light-catppuccin-latte", cx);
        window.render_frame(cx);
    })
    .expect("verify light tiles and select catppuccin latte");
    wait_until_app(cx, &|app| {
        RisukoPalette::current(app).scheme
            == ActiveColorScheme::Light(LightColorScheme::CatppuccinLatte)
    });
    assert_eq!(
        core_cfg_str(&core, "color-scheme-light").as_deref(),
        Some("catppuccin-latte")
    );
    cx.read(|app| {
        assert_eq!(
            RisukoPalette::current(app).scheme,
            ActiveColorScheme::Light(LightColorScheme::CatppuccinLatte)
        );
        assert_eq!(Theme::global(app).colors.background, rgb(0xeff1f5).into());
        assert_eq!(
            Theme::global(app).colors.primary_foreground,
            gpui_kit::white()
        );
    });

    cx.update_window(handle, |_, window, cx| {
        window.click("theme-card-dark", cx);
        window.render_frame(cx);
    })
    .expect("switch to dark mode");
    wait_until_app(cx, &|app| RisukoPalette::current(app).is_dark);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_tiles_present(window, &DARK_SCHEME_TILES, "dark-mode");
        assert!(window
            .try_find("color-scheme-light-catppuccin-latte")
            .is_none());
        window.click("color-scheme-dark-catppuccin-mocha", cx);
        window.render_frame(cx);
    })
    .expect("verify dark tiles and select catppuccin mocha");
    wait_until_app(cx, &|app| {
        RisukoPalette::current(app).scheme
            == ActiveColorScheme::Dark(DarkColorScheme::CatppuccinMocha)
    });
    assert_eq!(
        core_cfg_str(&core, "color-scheme-dark").as_deref(),
        Some("catppuccin-mocha")
    );
    cx.read(|app| {
        assert_eq!(Theme::global(app).colors.background, rgb(0x1e1e2e).into());
        assert_eq!(
            Theme::global(app).colors.primary_foreground,
            rgb(0x11111b).into()
        );
    });

    cx.update_window(handle, |_, window, cx| {
        window.click("color-scheme-dark-catppuccin-frappe", cx);
        window.render_frame(cx);
    })
    .expect("select catppuccin frappe");
    wait_until_app(cx, &|app| {
        RisukoPalette::current(app).scheme
            == ActiveColorScheme::Dark(DarkColorScheme::CatppuccinFrappe)
    });
    assert_eq!(
        core_cfg_str(&core, "color-scheme-dark").as_deref(),
        Some("catppuccin-frappe")
    );
    cx.read(|app| {
        assert_eq!(Theme::global(app).colors.background, rgb(0x303446).into());
    });

    cx.update_window(handle, |_, window, cx| {
        window.click("theme-card-auto", cx);
        window.render_frame(cx);
    })
    .expect("switch back to auto mode");
    assert!(wait_until_window(cx, handle, &|w| {
        core_cfg_str(&core, "theme").as_deref() == Some("auto")
            && w.try_find("color-scheme-light-default").is_some()
    }));
    assert!(both_pickers_shown(cx, handle));

    let persisted = core.get_config().expect("auto cfg");
    assert_auto_and_unknown_fallbacks(&persisted, cx);
}

fn custom_dark_scheme(core: &RisukoCore) -> serde_json::Value {
    core.get_config()
        .ok()
        .and_then(|c| c.get("color-scheme-custom-dark").cloned())
        .unwrap_or_default()
}

#[gpui_kit::test]
fn appearance_custom_color_scheme_copies_and_resets(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true).expect("temp core");
    let c = core.clone();
    core.runtime_handle()
        .block_on(async move {
            c.save_preference(
                json!({ "theme": "dark", "color-scheme-dark": "nord" }),
                true,
            )
            .await
        })
        .expect("start from dark nord");
    let nord = CustomColorScheme::copy_of(BuiltInColorScheme::Dark(DarkColorScheme::Nord));
    let handle =
        open_workspace(cx, &core, ShellBus::new(), tall_window_opts()).expect("open window");

    cx.update_window(handle, |_, window, cx| {
        window.click("nav-preferences", cx);
        window.render_frame(cx);
        window.click("pref-tab-appearance", cx);
        window.render_frame(cx);
        assert!(window.try_find("color-scheme-custom-dark-accent").is_none());
        window.click("color-scheme-dark-custom", cx);
        window.render_frame(cx);
    })
    .expect("select the custom dark scheme");
    wait_until_app(cx, &|app| {
        RisukoPalette::current(app).scheme == ActiveColorScheme::Custom(nord)
    });
    assert_eq!(
        core_cfg_str(&core, "color-scheme-dark").as_deref(),
        Some("custom")
    );
    assert_eq!(custom_dark_scheme(&core), nord.to_value());
    cx.read(|app| {
        assert_eq!(
            RisukoPalette::current(app).scheme,
            ActiveColorScheme::Custom(nord)
        );
        assert_eq!(Theme::global(app).colors.background, rgb(0x2e3440).into());
    });

    let edited = nord.with_color(ColorRole::Accent, 0xff00ff);
    let c = core.clone();
    core.runtime_handle()
        .block_on(async move {
            c.save_preference(
                json!({ "color-scheme-custom-dark": edited.to_value() }),
                true,
            )
            .await
        })
        .expect("save an edited accent");
    assert_eq!(custom_dark_scheme(&core)["accent"], "#ff00ff");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        for role in ColorRole::ALL {
            let id = SharedString::from(format!("color-scheme-custom-dark-{}", role.key()));
            assert!(window.try_find(id).is_some(), "missing {role:?} field");
        }
        window.click("color-scheme-custom-dark-reset", cx);
        window.render_frame(cx);
    })
    .expect("reset the custom scheme");
    wait_until_app(cx, &|_| custom_dark_scheme(&core) == nord.to_value());
    assert_eq!(custom_dark_scheme(&core), nord.to_value());
    cx.read(|app| {
        assert_eq!(
            RisukoPalette::current(app).scheme,
            ActiveColorScheme::Custom(nord)
        );
    });
}

type Rect = Bounds<gpui_kit::Pixels>;
type Step<T> = Result<T, String>;

fn edges(b: Rect) -> [f32; 4] {
    [b.left(), b.top(), b.right(), b.bottom()].map(f32::from)
}

fn near(a: Rect, b: Rect) -> bool {
    edges(a)
        .iter()
        .zip(edges(b))
        .all(|(a, b)| (a - b).abs() < 1.5)
}

fn travelled(from: Rect, to: Rect, now: Rect) -> f32 {
    let (from, to, now) = (edges(from), edges(to), edges(now));
    let along: Vec<f32> = (0..4)
        .filter(|i| (to[*i] - from[*i]).abs() > 40.)
        .map(|i| (now[i] - from[i]) / (to[i] - from[i]))
        .collect();
    let p = along[0];
    assert!(
        along.iter().all(|other| (other - p).abs() < 0.03),
        "every edge must share one progress: {along:?}"
    );
    p
}

struct DetailRig<'a> {
    cx: &'a mut TestAppContext,
    handle: gpui_kit::AnyWindowHandle,
}

impl DetailRig<'_> {
    fn find(&mut self, id: &str) -> Step<Option<Rect>> {
        self.cx
            .update_window(self.handle, |_, window, cx| {
                window.render_frame(cx);
                find_bounds(window, id)
            })
            .map_err(|e| e.to_string())
    }

    fn bounds(&mut self, id: &str) -> Step<Rect> {
        self.find(id)?.ok_or_else(|| format!("{id} is missing"))
    }

    fn panel(&mut self) -> Step<Rect> {
        self.bounds("task-detail-panel")
    }

    fn panel_is_gone(&mut self) -> Step<bool> {
        Ok(self.find("task-detail-panel")?.is_none())
    }

    fn click(&mut self, id: &str) -> Step<()> {
        self.cx
            .update_window(self.handle, |_, window, cx| {
                window.render_frame(cx);
                window.click(id.to_string(), cx);
                window.render_frame(cx);
            })
            .map_err(|e| e.to_string())
    }

    fn press(&mut self, key: &str) -> Step<()> {
        self.cx
            .update_window(self.handle, |_, window, cx| {
                window.press(key, cx);
                window.render_frame(cx);
            })
            .map_err(|e| e.to_string())
    }

    fn advance(&mut self, ms: u64) {
        self.cx.executor().advance_clock(Duration::from_millis(ms));
    }

    fn fly(&mut self, from: Rect, to: Rect) -> Step<Vec<f32>> {
        (0..7)
            .map(|_| {
                self.advance(50);
                Ok(travelled(from, to, self.panel()?))
            })
            .collect()
    }
}

fn add_paused_tasks(core: &Arc<RisukoCore>, names: &[&str]) -> Step<Vec<String>> {
    let c = core.clone();
    let uris: Vec<String> = names
        .iter()
        .map(|name| format!("http://127.0.0.1:9/{name}"))
        .collect();
    core.runtime_handle().block_on(async move {
        c.start_engine().await?;
        let mut gids = Vec::new();
        for uri in uris {
            let options = Some(json!({ "pause": "true" }));
            gids.extend(c.add_uri(vec![uri], None, options).await?);
        }
        Ok(gids)
    })
}

fn detail_flight_case(cx: &mut TestAppContext, width: f32, dock: Rect) -> Step<()> {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true)?;
    let gids = add_paused_tasks(&core, &["one.iso", "two.iso"])?;
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            size(px(width), px(800.)),
        ))),
        ..Default::default()
    };
    let handle = open_workspace(cx, &core, ShellBus::new(), opts)?;
    let row_ids: Vec<String> = gids.iter().map(|gid| format!("task-row-{gid}")).collect();
    assert!(wait_until_window(cx, handle, &|w| {
        row_ids.iter().all(|id| find_bounds(w, id).is_some())
    }));
    cx.update(|cx| cx.set_reduce_motion(false));
    let mut rig = DetailRig { cx, handle };
    for _ in 0..20 {
        rig.bounds(&row_ids[0])?;
        rig.advance(50);
    }
    let row = rig.bounds(&row_ids[0])?;
    let open = format!("detail-{}", gids[0]);

    rig.click(&open)?;
    let start = rig.panel()?;
    assert!(near(start, row), "starts on its row: {start:?} vs {row:?}");
    let out = rig.fly(row, dock)?;
    assert!(out.windows(2).all(|w| w[1] > w[0]), "{out:?}");
    assert!(out[6] < 1., "still moving at 350ms: {out:?}");
    rig.advance(50);
    assert!(near(rig.panel()?, dock), "docked at 400ms");

    rig.press("escape")?;
    assert!(near(rig.panel()?, dock), "leaves the dock");
    let back = rig.fly(row, dock)?;
    for (out, back) in out.iter().zip(&back) {
        assert!((out + back - 1.).abs() < 0.03, "retraces: {out} {back}");
    }
    rig.advance(50);
    assert!(rig.panel_is_gone()?, "gone at 400ms");
    let landed = rig.bounds(&row_ids[0])?;
    assert!(near(landed, row), "row is back: {landed:?} vs {row:?}");

    rig.click(&open)?;
    rig.advance(60);
    let before = rig.panel()?;
    rig.press("escape")?;
    assert!(near(before, rig.panel()?), "turns around in place");
    rig.advance(400);
    assert!(rig.panel_is_gone()?);

    let c = core.clone();
    core.runtime_handle()
        .block_on(async move { c.stop_engine().await })
}

#[gpui_kit::test]
fn task_row_flies_into_the_inline_detail_pane_and_back(cx: &mut TestAppContext) {
    let dock = Bounds::new(point(px(900.), px(36.)), size(px(380.), px(764.)));
    detail_flight_case(cx, 1280., dock).expect("inline flight");
}

fn replaced_pane_case(cx: &mut TestAppContext) -> Step<()> {
    cx.executor().allow_parking();
    let (_tmp, core) = temp_core(true)?;
    let gids = add_paused_tasks(&core, &["one.iso", "two.iso"])?;
    let dock = Bounds::new(point(px(900.), px(36.)), size(px(380.), px(764.)));
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            size(px(1280.), px(800.)),
        ))),
        ..Default::default()
    };
    let handle = open_workspace(cx, &core, ShellBus::new(), opts)?;
    let row_ids: Vec<String> = gids.iter().map(|gid| format!("task-row-{gid}")).collect();
    assert!(wait_until_window(cx, handle, &|w| {
        row_ids.iter().all(|id| find_bounds(w, id).is_some())
    }));
    cx.update(|cx| cx.set_reduce_motion(false));
    let mut rig = DetailRig { cx, handle };
    for _ in 0..20 {
        rig.bounds(&row_ids[0])?;
        rig.advance(50);
    }

    let mut rows = Vec::new();
    for (gid, id) in gids.iter().zip(&row_ids) {
        rows.push((f32::from(rig.bounds(id)?.top()), gid));
    }
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rig.click(&format!("detail-{}", rows[0].1))?;
    rig.advance(400);
    assert!(near(rig.panel()?, dock), "first pane docked");

    rig.click(&format!("detail-{}", rows[1].1))?;
    rig.advance(50);
    let flying = rig.panel()?;
    let close = point(dock.right() - px(29.), dock.top() + px(25.));
    assert!(!flying.contains(&close), "close is uncovered: {flying:?}");
    rig.cx
        .update_window(rig.handle, |_, window, cx| {
            window.drag(close, close, cx);
            window.render_frame(cx);
        })
        .map_err(|e| e.to_string())?;
    rig.advance(400);
    assert!(near(rig.panel()?, dock), "second pane still docks");

    let c = core.clone();
    core.runtime_handle()
        .block_on(async move { c.stop_engine().await })
}

#[gpui_kit::test]
fn a_replaced_detail_pane_ignores_clicks(cx: &mut TestAppContext) {
    replaced_pane_case(cx).expect("replace the inline pane");
}

#[gpui_kit::test]
fn task_row_flies_into_the_detail_sheet_and_back(cx: &mut TestAppContext) {
    let dock = Bounds::new(point(px(240.), px(0.)), size(px(720.), px(800.)));
    detail_flight_case(cx, 960., dock).expect("sheet flight");
}
