use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::{
    point, px, size, AnyWindowHandle, App, AppContext as _, AsyncApp, Bounds, DisplayId, Global,
    Pixels, Size, WeakEntity, Window, WindowBounds, WindowDecorations, WindowKind, WindowOptions,
};
use risuko_core::runtime_policies::CoreEvent;
use risuko_core::RisukoCore;
use tokio::sync::broadcast::error::RecvError;

use crate::shell::{
    clipboard_watcher, os_services, single_instance, tray, updater, ShellBus, ShellCommand,
};
use crate::ui::clip_prompt_view::ClipPromptView;
use crate::ui::flyout_view::FlyoutView;
use crate::ui::model::{DesktopConfig, NotifyMode, ProgressBarMode, SpeedometerMode};
use crate::ui::toast;
use crate::ui::workspace_view::WorkspaceView;
use crate::ui::{run_on_core, spawn_on_core};
use risuko_core::TaskViewFilter;

const POPUP_MARGIN_X: f64 = 10.0;
const POPUP_MARGIN_Y: f64 = 6.0;
const FLYOUT_BLUR_DEBOUNCE: Duration = Duration::from_millis(250);

pub struct AppLifecycle {
    guard: Arc<Mutex<Option<single_instance::SingleInstanceGuard>>>,
    restarting: Arc<AtomicBool>,
}

impl Global for AppLifecycle {}

pub fn install_app_lifecycle(
    guard: Arc<Mutex<Option<single_instance::SingleInstanceGuard>>>,
    cx: &mut App,
) {
    cx.set_global(AppLifecycle {
        guard,
        restarting: Arc::new(AtomicBool::new(false)),
    });
}

pub fn release_single_instance_guard(cx: &App) {
    if let Some(lifecycle) = cx.try_global::<AppLifecycle>() {
        if let Ok(guard) = lifecycle.guard.lock() {
            if let Some(ref g) = *guard {
                g.cleanup();
            }
        }
    }
}

pub fn restore_single_instance_guard(cx: &App) {
    if let Some(lifecycle) = cx.try_global::<AppLifecycle>() {
        if let Ok(guard) = lifecycle.guard.lock() {
            if let Some(ref g) = *guard {
                g.restore();
            }
        }
    }
}

#[derive(Clone)]
pub struct FlyoutSavedState {
    pub filter: TaskViewFilter,
    pub search: String,
}

impl Default for FlyoutSavedState {
    fn default() -> Self {
        Self {
            filter: TaskViewFilter::All,
            search: String::new(),
        }
    }
}

#[derive(Clone)]
pub struct WorkspaceSavedState {
    pub section: crate::ui::NavSection,
    pub filter: TaskViewFilter,
    pub search: String,
    pub selected_tag: Option<String>,
    pub page: usize,
}

impl Default for WorkspaceSavedState {
    fn default() -> Self {
        Self {
            section: crate::ui::NavSection::Tasks,
            filter: TaskViewFilter::All,
            search: String::new(),
            selected_tag: None,
            page: 1,
        }
    }
}

#[derive(Default)]
pub struct WindowRegistry {
    pub main: Option<AnyWindowHandle>,
    pub main_view: Option<WeakEntity<WorkspaceView>>,
    pub last_main_bounds: Option<Bounds<Pixels>>,
    pub workspace_saved: Option<WorkspaceSavedState>,
    pub pending_auto_update: Option<updater::UpdateInfo>,
    pub flyout: Option<AnyWindowHandle>,
    pub flyout_view: Option<WeakEntity<FlyoutView>>,
    pub flyout_saved: FlyoutSavedState,
    pub clip_prompt: Option<AnyWindowHandle>,
    pub last_flyout_blur: Option<Instant>,
    pub last_scale_factor: Option<f64>,
    pub restart_requests: usize,
}

impl Global for WindowRegistry {}

pub fn save_workspace_state(state: WorkspaceSavedState, cx: &mut App) {
    registry_mut(cx).workspace_saved = Some(state);
}

pub fn take_workspace_state(cx: &mut App) -> Option<WorkspaceSavedState> {
    registry_mut(cx).workspace_saved.take()
}

pub fn take_pending_auto_update(cx: &mut App) -> Option<updater::UpdateInfo> {
    registry_mut(cx).pending_auto_update.take()
}

pub fn save_flyout_state(filter: TaskViewFilter, search: String, cx: &mut App) {
    let reg = registry_mut(cx);
    reg.flyout_saved = FlyoutSavedState { filter, search };
}

pub fn load_flyout_state(cx: &App) -> FlyoutSavedState {
    cx.try_global::<WindowRegistry>()
        .map(|r| r.flyout_saved.clone())
        .unwrap_or_default()
}

fn registry_mut(cx: &mut App) -> &mut WindowRegistry {
    if !cx.has_global::<WindowRegistry>() {
        cx.set_global(WindowRegistry::default());
    }
    cx.global_mut::<WindowRegistry>()
}

pub fn register_main_window(
    handle: AnyWindowHandle,
    view: WeakEntity<WorkspaceView>,
    cx: &mut App,
) {
    let reg = registry_mut(cx);
    reg.main = Some(handle);
    reg.main_view = Some(view);
}

pub fn note_flyout_blur(cx: &mut App) {
    registry_mut(cx).last_flyout_blur = Some(Instant::now());
}

fn record_scale_factor(window: &Window, cx: &mut App) {
    let scale = f64::from(window.scale_factor());
    if scale > 0.0 {
        registry_mut(cx).last_scale_factor = Some(scale);
    }
}

pub fn close_main_window_direct(core: &Arc<RisukoCore>, window: &mut Window, cx: &mut App) {
    let cfg = DesktopConfig::load(core);
    let bounds = window.bounds();
    let saved_ws = cx
        .try_global::<WindowRegistry>()
        .and_then(|r| r.main_view.clone())
        .and_then(|v| v.upgrade())
        .map(|entity| entity.read(cx).snapshot_saved_state(cx));
    let reg = registry_mut(cx);
    reg.last_main_bounds = Some(bounds);
    if let Some(state) = saved_ws {
        reg.workspace_saved = Some(state);
    }
    reg.main = None;
    reg.main_view = None;
    window.remove_window();
    os_services::set_macos_activation_policy(cfg.run_mode, false);
}

pub fn close_main_to_tray(core: &Arc<RisukoCore>, cx: &mut App) {
    let cfg = DesktopConfig::load(core);
    if let Some(handle) = cx.try_global::<WindowRegistry>().and_then(|r| r.main) {
        let saved_ws = cx
            .try_global::<WindowRegistry>()
            .and_then(|r| r.main_view.clone())
            .and_then(|v| v.upgrade())
            .map(|entity| entity.read(cx).snapshot_saved_state(cx));
        let mut saved_bounds = None;
        let _ = cx.update_window(handle, |_, window, _| {
            saved_bounds = Some(window.bounds());
            window.remove_window();
        });
        let reg = registry_mut(cx);
        if let Some(b) = saved_bounds {
            reg.last_main_bounds = Some(b);
        }
        if let Some(state) = saved_ws {
            reg.workspace_saved = Some(state);
        }
        reg.main = None;
        reg.main_view = None;
    }
    os_services::set_macos_activation_policy(cfg.run_mode, false);
}

fn notify_restart_failure(core: &Arc<RisukoCore>, err: &str, cx: &mut AsyncApp) {
    let msg = core.i18n().t_args("app.restart-failed", &[("error", err)]);
    let core_ui = core.clone();
    cx.update(|cx| {
        with_main_workspace(&core_ui, false, cx, |_, window, cx| {
            toast::error(msg, window, cx);
        });
    });
}

pub fn perform_app_restart(core: &Arc<RisukoCore>, cx: &mut App) {
    registry_mut(cx).restart_requests += 1;
    let Some(lifecycle) = cx.try_global::<AppLifecycle>() else {
        return;
    };
    if lifecycle.restarting.swap(true, Ordering::SeqCst) {
        return;
    }
    let guard = lifecycle.guard.clone();
    let restarting = lifecycle.restarting.clone();
    let rx = run_on_core(core, |c| async move {
        let _ = tokio::task::spawn_blocking(os_services::cleanup_download_inhibit).await;
        c.stop_engine().await
    });
    let core_retry = core.clone();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let stop_res = match rx.await {
            Ok(res) => res,
            Err(_) => Err("Engine stop cancelled".to_string()),
        };
        if let Err(err) = stop_res {
            tracing::error!("Engine stop before restart failed: {err}");
            notify_restart_failure(&core_retry, &err, cx);
            let _ = run_on_core(&core_retry, |c| async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let _ = c.start_engine().await;
            })
            .await;
            restarting.store(false, Ordering::SeqCst);
            return;
        }
        let taken_guard = guard.lock().ok().and_then(|mut slot| slot.take());
        if let Some(ref g) = taken_guard {
            g.cleanup();
        }
        match os_services::relaunch_current_exe() {
            Ok(()) => {
                cx.update(|cx| cx.quit());
            }
            Err(err) => {
                tracing::error!("Failed to relaunch Risuko executable: {err}");
                if let Some(g) = taken_guard {
                    g.restore();
                    if let Ok(mut slot) = guard.lock() {
                        *slot = Some(g);
                    }
                }
                notify_restart_failure(&core_retry, &err, cx);
                let _ = run_on_core(&core_retry, |c| async move {
                    let _ = c.start_engine().await;
                })
                .await;
                restarting.store(false, Ordering::SeqCst);
            }
        }
    })
    .detach();
}

struct ShellRuntimeInstalled;
impl Global for ShellRuntimeInstalled {}

fn main_window_if_alive(cx: &mut App) -> Option<(AnyWindowHandle, WeakEntity<WorkspaceView>)> {
    let reg = cx.try_global::<WindowRegistry>()?;
    let handle = reg.main?;
    let view = reg.main_view.clone()?;
    view.upgrade()?;
    let alive = cx.update_window(handle, |_, _, _| ()).is_ok();
    alive.then_some((handle, view))
}

fn with_main_workspace(
    core: &Arc<RisukoCore>,
    open_if_closed: bool,
    cx: &mut App,
    f: impl FnOnce(&mut WorkspaceView, &mut Window, &mut gpui_kit::Context<WorkspaceView>),
) {
    let target = match main_window_if_alive(cx) {
        Some(pair) => Some(pair),
        None if open_if_closed => {
            open_or_focus_main(core.clone(), cx);
            main_window_if_alive(cx)
        }
        None => None,
    };
    if let Some((handle, view)) = target {
        let _ = cx.update_window(handle, |_, window, cx| {
            let _ = view.update(cx, |ws, cx| f(ws, window, cx));
        });
    }
}

pub fn install_shell_runtime(core: Arc<RisukoCore>, cx: &mut App) {
    if cx.has_global::<ShellRuntimeInstalled>() {
        return;
    }
    cx.set_global(ShellRuntimeInstalled);

    let mut core_rx = core.subscribe();
    let (ev_tx, ev_rx) = async_channel::unbounded::<CoreEvent>();
    core.runtime_handle().spawn(async move {
        loop {
            match core_rx.recv().await {
                Ok(ev) => {
                    if ev_tx.send(ev).await.is_err() {
                        break;
                    }
                }
                Err(RecvError::Lagged(n)) => {
                    tracing::warn!("Core event receiver lagged by {n} events; resyncing tasks");
                    if ev_tx.send(CoreEvent::TaskListChanged).await.is_err() {
                        break;
                    }
                }
                Err(RecvError::Closed) => break,
            }
        }
    });

    let ev_core = core.clone();
    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Ok(ev) = ev_rx.recv().await {
            let core_ref = ev_core.clone();
            cx.update(move |cx| handle_app_core_event(&core_ref, ev, cx));
        }
    })
    .detach();

    if let Some(bus_rx) = cx.try_global::<ShellBus>().map(|b| b.rx.clone()) {
        let cmd_core = core;
        cx.spawn(async move |cx: &mut AsyncApp| {
            while let Ok(cmd) = bus_rx.recv().await {
                let core_ref = cmd_core.clone();
                cx.update(move |cx| handle_app_shell_command(&core_ref, cmd, cx));
            }
        })
        .detach();
    }
}

fn notify_flyout_refresh(cx: &mut App) {
    let pair = cx
        .try_global::<WindowRegistry>()
        .and_then(|r| Some((r.flyout?, r.flyout_view.clone()?)));
    if let Some((handle, view)) = pair {
        let _ = cx.update_window(handle, |_, window, cx| {
            let _ = view.update(cx, |flyout, cx| {
                flyout.refresh_from_core_event(window, cx);
            });
        });
    }
}

fn handle_download_complete_shell(
    core: &Arc<RisukoCore>,
    name: &str,
    folder_path: Option<&String>,
    seeded: bool,
) {
    if let Some(path) = folder_path {
        os_services::add_recent_document(std::path::Path::new(path));
    }
    if DesktopConfig::load(core).task_notification != NotifyMode::Enabled {
        return;
    }
    let t = core.i18n();
    let (title, body) = if seeded {
        (
            t.t("task.bt-download-complete-notify"),
            format!("{name}\n{}", t.t("task.bt-download-complete-tips")),
        )
    } else {
        (t.t("task.download-complete-notify"), name.to_string())
    };
    let reveal_path = folder_path.cloned();
    spawn_on_core(core, |_| async move {
        os_services::send_os_notification(title, body, reveal_path).await;
    });
}

fn handle_shutdown_triggered(core: &Arc<RisukoCore>, cx: &mut App) {
    let core_shutdown = core.clone();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let rx = run_on_core(&core_shutdown, |c| async move {
            let _ = tokio::task::spawn_blocking(os_services::cleanup_download_inhibit).await;
            if let Err(err) = c.stop_engine().await {
                tracing::warn!("Engine stop before shutdown failed: {err}");
            }
            os_services::shutdown_system().await
        });
        if let Ok(Err(err)) = rx.await {
            tracing::error!("System shutdown failed: {err}");
            let msg = core_shutdown.i18n().t("preferences.shutdown-failed");
            cx.update(|cx| {
                with_main_workspace(&core_shutdown, false, cx, |_, window, cx| {
                    toast::error(msg, window, cx);
                });
            });
        }
    })
    .detach();
}

fn handle_app_core_event(core: &Arc<RisukoCore>, ev: CoreEvent, cx: &mut App) {
    match ev {
        CoreEvent::GlobalStatUpdated {
            download_speed,
            upload_speed,
            num_active,
            progress,
            ..
        } => {
            let cfg = DesktopConfig::load(core);
            let t = core.i18n();
            tray::update_tray_speed(
                cx,
                download_speed,
                upload_speed,
                num_active > 0,
                cfg.tray_speedometer == SpeedometerMode::Visible,
                &t,
            );
            os_services::set_taskbar_progress(
                progress,
                cfg.progress_bar == ProgressBarMode::Visible,
            );
            with_main_workspace(core, false, cx, |ws, window, cx| {
                ws.handle_ui_core_event(ev, window, cx);
            });
            notify_flyout_refresh(cx);
        }
        CoreEvent::DownloadComplete {
            ref name,
            ref folder_path,
            seeded,
            ..
        } => {
            handle_download_complete_shell(core, name, folder_path.as_ref(), seeded);
            with_main_workspace(core, false, cx, |ws, window, cx| {
                ws.handle_ui_core_event(ev, window, cx);
            });
            notify_flyout_refresh(cx);
        }
        CoreEvent::DownloadError { .. } | CoreEvent::TaskListChanged => {
            with_main_workspace(core, false, cx, |ws, window, cx| {
                ws.handle_ui_core_event(ev, window, cx);
            });
            notify_flyout_refresh(cx);
        }
        CoreEvent::DownloadActivityChanged { downloading } => {
            spawn_on_core(core, |_| async move {
                let _ = tokio::task::spawn_blocking(move || {
                    os_services::set_sleep_inhibit(downloading);
                })
                .await;
            });
        }
        CoreEvent::ShutdownTriggered => handle_shutdown_triggered(core, cx),
        CoreEvent::MissedSchedules { ref gids, .. } if !gids.is_empty() => {
            with_main_workspace(core, true, cx, |ws, window, cx| {
                ws.handle_ui_core_event(ev, window, cx);
            });
        }
        CoreEvent::CloudflareChallenge { .. } | CoreEvent::ScriptApprovalRequired { .. } => {
            with_main_workspace(core, true, cx, |ws, window, cx| {
                ws.handle_ui_core_event(ev, window, cx);
            });
        }
        CoreEvent::DownloadStarted { .. }
        | CoreEvent::DownloadStopped { .. }
        | CoreEvent::DownloadPaused { .. }
        | CoreEvent::MissedSchedules { .. }
        | CoreEvent::ShutdownCountdown { .. }
        | CoreEvent::ShareUpdated
        | CoreEvent::AuthChanged
        | CoreEvent::UploadChanged { .. } => {
            with_main_workspace(core, false, cx, |ws, window, cx| {
                ws.handle_ui_core_event(ev, window, cx);
            });
        }
    }
}

fn handle_app_shell_command(core: &Arc<RisukoCore>, cmd: ShellCommand, cx: &mut App) {
    match cmd {
        ShellCommand::ShowMain | ShellCommand::BringAllToFront => {
            open_or_focus_main(core.clone(), cx);
        }
        ShellCommand::HideMain | ShellCommand::CloseWindow => close_main_to_tray(core, cx),
        ShellCommand::MinimizeWindow => {
            if let Some((handle, _)) = main_window_if_alive(cx) {
                let _ = cx.update_window(handle, |_, window, _| window.minimize_window());
            }
        }
        ShellCommand::MaximizeWindow => {
            if let Some((handle, _)) = main_window_if_alive(cx) {
                let _ = cx.update_window(handle, |_, window, _| window.zoom_window());
            }
        }
        ShellCommand::ToggleFullscreen => {
            if let Some((handle, _)) = main_window_if_alive(cx) {
                let _ = cx.update_window(handle, |_, window, _| window.toggle_fullscreen());
            }
        }
        ShellCommand::ToggleFlyout => toggle_flyout(core.clone(), cx),
        ShellCommand::HideFlyout => close_flyout(core, cx),
        ShellCommand::ShowClipPrompt(uri) => {
            if DesktopConfig::load(core).legal_accepted {
                show_clip_prompt(core.clone(), uri, cx);
            }
        }
        ShellCommand::HideClipPrompt => close_clip_prompt(core, cx),
        ShellCommand::PauseAll | ShellCommand::ResumeAll => {
            let pause = matches!(cmd, ShellCommand::PauseAll);
            if main_window_if_alive(cx).is_some() {
                with_main_workspace(core, false, cx, |ws, window, cx| {
                    ws.handle_shell_command(cmd, window, cx);
                });
            } else {
                spawn_on_core(core, move |c| async move {
                    let _ = if pause {
                        c.pause_all().await
                    } else {
                        c.unpause_all().await
                    };
                });
            }
        }
        ShellCommand::QuitNow => {
            let rx = run_on_core(core, |core| async move {
                let _ = tokio::task::spawn_blocking(os_services::cleanup_download_inhibit).await;
                let _ = core.stop_engine().await;
            });
            cx.spawn(async move |cx: &mut AsyncApp| {
                let _ = rx.await;
                cx.update(|cx| cx.quit());
            })
            .detach();
        }
        ShellCommand::RestartApp => {
            let t = core.i18n();
            with_main_workspace(core, false, cx, |_, window, cx| {
                toast::info(t.t("app.update-relaunching"), window, cx);
            });
            perform_app_restart(core, cx);
        }
        ShellCommand::AutoUpdateAvailable(info) => {
            if main_window_if_alive(cx).is_some() {
                with_main_workspace(core, false, cx, |ws, window, cx| {
                    ws.handle_shell_command(ShellCommand::AutoUpdateAvailable(info), window, cx);
                });
            } else {
                registry_mut(cx).pending_auto_update = Some(info);
            }
        }
        ShellCommand::ClipPromptAccept(_)
        | ShellCommand::OpenNewTask(_)
        | ShellCommand::OpenNewBtTask
        | ShellCommand::OpenCreateTorrent
        | ShellCommand::OpenFileDialog
        | ShellCommand::OpenLocalFile(_)
        | ShellCommand::OpenDeepLink(_)
        | ShellCommand::NavigateTasks
        | ShellCommand::NavigatePreferences
        | ShellCommand::CheckForUpdates
        | ShellCommand::ShowAbout
        | ShellCommand::ConfirmQuit => {
            with_main_workspace(core, true, cx, |ws, window, cx| {
                ws.handle_shell_command(cmd, window, cx);
            });
        }
        ShellCommand::ReloadUi
        | ShellCommand::FocusSearch
        | ShellCommand::SelectAllTasks
        | ShellCommand::PauseSelectedTasks
        | ShellCommand::ResumeSelectedTasks
        | ShellCommand::ClearRecentTasks
        | ShellCommand::DeleteSelectedTasks => {
            with_main_workspace(core, false, cx, |ws, window, cx| {
                ws.handle_shell_command(cmd, window, cx);
            });
        }
    }
}

fn popup_origin(
    icon: Option<(f64, f64, f64, f64)>,
    work: (f64, f64, f64, f64),
    win: (f64, f64),
    bottom_default: bool,
) -> (f64, f64) {
    let (wa_x, wa_y, wa_w, wa_h) = work;
    let (win_w, win_h) = win;

    let (min_x, max_x) = if wa_w >= win_w + POPUP_MARGIN_X * 2.0 {
        (wa_x + POPUP_MARGIN_X, wa_x + wa_w - win_w - POPUP_MARGIN_X)
    } else {
        (wa_x, (wa_x + wa_w - win_w).max(wa_x))
    };
    let (min_y, max_y) = if wa_h >= win_h + POPUP_MARGIN_Y * 2.0 {
        (wa_y + POPUP_MARGIN_Y, wa_y + wa_h - win_h - POPUP_MARGIN_Y)
    } else {
        (wa_y, (wa_y + wa_h - win_h).max(wa_y))
    };

    if let Some((ix, iy, iw, ih)) = icon.filter(|(_, _, w, h)| *w > 0.0 || *h > 0.0) {
        let icon_center_x = ix + iw / 2.0;
        let icon_center_y = iy + ih / 2.0;
        let in_top_half = icon_center_y < wa_y + wa_h / 2.0;
        let x = (icon_center_x - win_w / 2.0).clamp(min_x, max_x);
        let raw_y = if in_top_half {
            (iy + ih).max(wa_y) + POPUP_MARGIN_Y
        } else {
            iy - win_h - POPUP_MARGIN_Y
        };
        (x, raw_y.clamp(min_y, max_y))
    } else {
        let y = if bottom_default { max_y } else { min_y };
        (max_x, y)
    }
}

fn popup_window_placement(win_size: Size<Pixels>, cx: &App) -> (Option<DisplayId>, Bounds<Pixels>) {
    let win_w = f64::from(f32::from(win_size.width));
    let win_h = f64::from(f32::from(win_size.height));

    #[cfg(target_os = "macos")]
    if let Some(anchor) = tray::macos_popup_screen_and_anchor(cx) {
        let target_id =
            (anchor.display_id != 0).then(|| DisplayId::new(u64::from(anchor.display_id)));
        let display_id = target_id
            .and_then(|id| {
                cx.displays()
                    .into_iter()
                    .find(|d| d.id() == id)
                    .map(|d| d.id())
            })
            .or_else(|| cx.primary_display().map(|d| d.id()));
        let (x, y) = popup_origin(anchor.icon, anchor.work, (win_w, win_h), false);
        return (
            display_id,
            Bounds::new(point(px(x as f32), px(y as f32)), win_size),
        );
    }

    let primary = cx.primary_display();
    let display_id = primary.as_ref().map(|d| d.id());
    let work = primary
        .as_ref()
        .map(|d| {
            let vb = d.visible_bounds();
            (
                f64::from(f32::from(vb.origin.x)),
                f64::from(f32::from(vb.origin.y)),
                f64::from(f32::from(vb.size.width)),
                f64::from(f32::from(vb.size.height)),
            )
        })
        .unwrap_or((0.0, 28.0, 1440.0, 872.0));

    #[cfg(not(target_os = "macos"))]
    let icon = tray::last_tray_anchor(cx).and_then(|a| {
        if a.width <= 0.0 && a.height <= 0.0 {
            return None;
        }
        let disp_w = primary
            .as_ref()
            .map(|d| f64::from(f32::from(d.bounds().size.width)))
            .unwrap_or(work.2);
        let fallback_scale = if disp_w > 0.0 && a.x > disp_w * 1.1 {
            2.0
        } else {
            1.0
        };
        let scale = cx
            .try_global::<WindowRegistry>()
            .and_then(|r| r.last_scale_factor)
            .filter(|&s| s > 0.0)
            .unwrap_or(fallback_scale);
        Some((a.x / scale, a.y / scale, a.width / scale, a.height / scale))
    });
    #[cfg(target_os = "macos")]
    let icon: Option<(f64, f64, f64, f64)> = None;

    let (x, y) = popup_origin(icon, work, (win_w, win_h), cfg!(target_os = "windows"));
    (
        display_id,
        Bounds::new(point(px(x as f32), px(y as f32)), win_size),
    )
}

pub fn open_or_focus_main(core: Arc<RisukoCore>, cx: &mut App) {
    let cfg = DesktopConfig::load(&core);
    os_services::set_macos_activation_policy(cfg.run_mode, true);
    cx.activate(true);

    if let Some(handle) = cx.try_global::<WindowRegistry>().and_then(|r| r.main) {
        if cx
            .update_window(handle, |_, window, _| window.activate_window())
            .is_ok()
        {
            return;
        }
    }

    let bounds = cx
        .try_global::<WindowRegistry>()
        .and_then(|r| r.last_main_bounds)
        .unwrap_or_else(|| Bounds::centered(None, size(px(1024.), px(768.)), cx));
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(478.), px(420.))),
        app_id: Some("app.risuko.Risuko".to_string()),
        titlebar: Some(gpui_kit::TitlebarOptions {
            title: Some("Risuko".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(14.), px(12.))),
        }),
        ..Default::default()
    };

    let (handle, view) = match gpui_kit::open_window(opts, cx, |window, cx| {
        cx.new(|cx| WorkspaceView::new(core.clone(), window, cx))
    }) {
        Ok(pair) => pair,
        Err(err) => {
            tracing::error!("Failed to open main window: {err}");
            return;
        }
    };
    register_main_window(handle, view.downgrade(), cx);
    let close_core = core.clone();
    let close_view = view.downgrade();
    let focus_core = core.clone();
    let _ = cx.update_window(handle, |_, window, cx| {
        record_scale_factor(window, cx);
        window.on_window_should_close(cx, move |window, cx| {
            let cfg = DesktopConfig::load(&close_core);
            if !cfg.legal_accepted {
                if let Some(bus) = cx.try_global::<ShellBus>() {
                    bus.send(ShellCommand::QuitNow);
                }
                return false;
            }
            let saved = window.bounds();
            let saved_ws = close_view
                .upgrade()
                .map(|entity| entity.read(cx).snapshot_saved_state(cx));
            let reg = registry_mut(cx);
            reg.last_main_bounds = Some(saved);
            if let Some(state) = saved_ws {
                reg.workspace_saved = Some(state);
            }
            reg.main = None;
            reg.main_view = None;
            os_services::set_macos_activation_policy(cfg.run_mode, false);
            true
        });
        if cfg!(target_os = "linux") {
            let bus = cx.try_global::<ShellBus>().cloned();
            if let Some(bus) = bus {
                clipboard_watcher::check_on_focus(&focus_core, &bus);
            }
        }
        window.activate_window();
    });
}

fn popup_window_opts(win_size: Size<Pixels>, cx: &App) -> WindowOptions {
    let (display_id, bounds) = popup_window_placement(win_size, cx);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id,
        window_decorations: Some(WindowDecorations::Client),
        kind: WindowKind::PopUp,
        titlebar: None,
        is_resizable: false,
        ..Default::default()
    }
}

pub fn toggle_flyout(core: Arc<RisukoCore>, cx: &mut App) {
    if let Some(handle) = cx.try_global::<WindowRegistry>().and_then(|r| r.flyout) {
        let closed = cx
            .update_window(handle, |_, window, _| window.remove_window())
            .is_ok();
        let reg = registry_mut(cx);
        reg.flyout = None;
        reg.flyout_view = None;
        reg.last_flyout_blur = None;
        if main_window_if_alive(cx).is_none() {
            os_services::set_macos_activation_policy(DesktopConfig::load(&core).run_mode, false);
        }
        if closed {
            return;
        }
    }

    if let Some(last_blur) = cx
        .try_global::<WindowRegistry>()
        .and_then(|r| r.last_flyout_blur)
    {
        if last_blur.elapsed() < FLYOUT_BLUR_DEBOUNCE {
            registry_mut(cx).last_flyout_blur = None;
            return;
        }
    }

    let opts = popup_window_opts(size(px(396.), px(540.)), cx);
    match gpui_kit::open_window(opts, cx, |window, cx| {
        cx.new(|cx| FlyoutView::new(core.clone(), window, cx))
    }) {
        Ok((handle, view)) => {
            let reg = registry_mut(cx);
            reg.flyout = Some(handle);
            reg.flyout_view = Some(view.downgrade());
            reg.last_flyout_blur = None;
            let _ = cx.update_window(handle, |_, window, cx| record_scale_factor(window, cx));
        }
        Err(err) => tracing::warn!("Failed to open flyout window: {err}"),
    }
}

pub fn close_flyout(core: &Arc<RisukoCore>, cx: &mut App) {
    if let Some(handle) = cx.try_global::<WindowRegistry>().and_then(|r| r.flyout) {
        let _ = cx.update_window(handle, |_, window, _| window.remove_window());
        let reg = registry_mut(cx);
        reg.flyout = None;
        reg.flyout_view = None;
    }
    if main_window_if_alive(cx).is_none() {
        os_services::set_macos_activation_policy(DesktopConfig::load(core).run_mode, false);
    }
}

pub fn show_clip_prompt(core: Arc<RisukoCore>, uri: String, cx: &mut App) {
    close_clip_prompt(&core, cx);
    let opts = popup_window_opts(size(px(384.), px(156.)), cx);
    match gpui_kit::open_window(opts, cx, |window, cx| {
        cx.new(|cx| ClipPromptView::new(core.clone(), uri.clone(), window, cx))
    }) {
        Ok((handle, _)) => registry_mut(cx).clip_prompt = Some(handle),
        Err(err) => tracing::warn!("Failed to open clipboard prompt: {err}"),
    }
}

pub fn close_clip_prompt(core: &Arc<RisukoCore>, cx: &mut App) {
    if let Some(handle) = cx
        .try_global::<WindowRegistry>()
        .and_then(|r| r.clip_prompt)
    {
        let _ = cx.update_window(handle, |_, window, _| window.remove_window());
        registry_mut(cx).clip_prompt = None;
    }
    if main_window_if_alive(cx).is_none() {
        os_services::set_macos_activation_policy(DesktopConfig::load(core).run_mode, false);
    }
}

#[cfg(test)]
mod tests {
    use super::{popup_origin, POPUP_MARGIN_X, POPUP_MARGIN_Y};

    const MAC_WORK: (f64, f64, f64, f64) = (0.0, 37.0, 1512.0, 945.0);

    #[test]
    fn mac_top_right_tray_icon_clamps_to_right_edge() {
        let (x, y) = popup_origin(
            Some((1360.0, 0.0, 30.0, 37.0)),
            MAC_WORK,
            (376.0, 530.0),
            false,
        );
        assert_eq!(x, 1512.0 - 376.0 - POPUP_MARGIN_X);
        assert_eq!(y, 37.0 + POPUP_MARGIN_Y);
    }

    #[test]
    fn mac_fallback_without_icon_opens_at_top_right_edge() {
        let (x, y) = popup_origin(None, MAC_WORK, (376.0, 530.0), false);
        assert_eq!(x, 1512.0 - 376.0 - POPUP_MARGIN_X);
        assert_eq!(y, 37.0 + POPUP_MARGIN_Y);
    }

    #[test]
    fn windows_bottom_taskbar_opens_above_icon() {
        let work = (0.0, 0.0, 1920.0, 1040.0);
        let (x, y) = popup_origin(
            Some((1780.0, 1040.0, 32.0, 40.0)),
            work,
            (376.0, 530.0),
            true,
        );
        assert_eq!(x, 1920.0 - 376.0 - POPUP_MARGIN_X);
        assert_eq!(y, 1040.0 - 530.0 - POPUP_MARGIN_Y);
    }

    #[test]
    fn oversized_popup_clamps_safely_to_work_origin() {
        let (x, y) = popup_origin(
            Some((500.0, 0.0, 20.0, 24.0)),
            (10.0, 25.0, 300.0, 300.0),
            (500.0, 600.0),
            false,
        );
        assert_eq!((x, y), (10.0, 25.0));
    }
}
