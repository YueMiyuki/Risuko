use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use gpui_kit::{App, Global};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::bytes_to_size;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use super::os_services::updates_via_package_manager;
use super::speedometer::{render_speedometer_rgba, BADGE_HEIGHT, BADGE_WIDTH};
use super::{ShellBus, ShellCommand};

const TRAY_PNG: &[u8] = include_bytes!("../../../icons/icon.png");

#[derive(Clone, Copy, Debug)]
pub struct TrayAnchor {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

pub struct TrayGlobal {
    tray: TrayIcon,
    base_icon: Icon,
    anchor: Arc<Mutex<Option<TrayAnchor>>>,
    last_tooltip: Mutex<String>,
    last_icon_hash: Mutex<u64>,
}

impl Global for TrayGlobal {}

fn decode_base_icon() -> Result<Icon, String> {
    let img = image::load_from_memory(TRAY_PNG)
        .map_err(|e| e.to_string())?
        .resize_exact(44, 44, image::imageops::FilterType::Lanczos3)
        .into_rgba8();
    let (w, h) = img.dimensions();
    Icon::from_rgba(img.into_raw(), w, h).map_err(|e| e.to_string())
}

fn build_tray_menu(t: &I18n) -> Result<Menu, String> {
    let menu = Menu::new();
    let new_task = MenuItem::with_id("tray-new-task", t.t("task.new-task"), true, None);
    let new_bt_task = MenuItem::with_id("tray-new-bt-task", t.t("task.new-bt-task"), true, None);
    let open_file = MenuItem::with_id("tray-open-file", t.t("task.open-file"), true, None);
    let show = MenuItem::with_id("tray-show", t.t("app.show"), true, None);
    let quick_panel = MenuItem::with_id("tray-quick-panel", t.t("app.quick-panel"), true, None);
    let manual = MenuItem::with_id("tray-manual", t.t("help.manual"), true, None);
    let task_list = MenuItem::with_id("tray-task-list", t.t("app.task-list"), true, None);
    let preferences = MenuItem::with_id("tray-preferences", t.t("app.preferences"), true, None);
    let quit = MenuItem::with_id("tray-quit", t.t("app.quit"), true, None);

    let _ = menu.append_items(&[
        &new_task,
        &new_bt_task,
        &open_file,
        &PredefinedMenuItem::separator(),
        &show,
        &quick_panel,
        &manual,
    ]);
    if !updates_via_package_manager() {
        let check_updates = MenuItem::with_id(
            "tray-check-updates",
            t.t("app.check-for-updates"),
            true,
            None,
        );
        let _ = menu.append(&check_updates);
    }
    let _ = menu.append_items(&[
        &PredefinedMenuItem::separator(),
        &task_list,
        &preferences,
        &PredefinedMenuItem::separator(),
        &quit,
    ]);
    Ok(menu)
}

pub fn init_tray(cx: &mut App, bus: ShellBus, t: &I18n) {
    let Ok(base_icon) = decode_base_icon() else {
        tracing::warn!("Failed to decode tray icon PNG");
        return;
    };
    let Ok(menu) = build_tray_menu(t) else {
        return;
    };
    let anchor: Arc<Mutex<Option<TrayAnchor>>> = Arc::new(Mutex::new(None));
    let anchor_for_ev = anchor.clone();
    let bus_for_tray = bus.clone();

    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        match &event {
            TrayIconEvent::Click { rect, .. }
            | TrayIconEvent::DoubleClick { rect, .. }
            | TrayIconEvent::Enter { rect, .. }
            | TrayIconEvent::Move { rect, .. } => {
                if let Ok(mut slot) = anchor_for_ev.lock() {
                    *slot = Some(TrayAnchor {
                        x: rect.position.x,
                        y: rect.position.y,
                        width: rect.size.width as f64,
                        height: rect.size.height as f64,
                    });
                }
            }
            _ => {}
        }
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            bus_for_tray.send(ShellCommand::ToggleFlyout);
        }
    }));

    let bus_for_menu = bus;
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| match event.id().0.as_str() {
        "tray-new-task" => bus_for_menu.send(ShellCommand::OpenNewTask(None)),
        "tray-new-bt-task" => bus_for_menu.send(ShellCommand::OpenNewBtTask),
        "tray-open-file" => bus_for_menu.send(ShellCommand::OpenFileDialog),
        "tray-show" => bus_for_menu.send(ShellCommand::ShowMain),
        "tray-quick-panel" => bus_for_menu.send(ShellCommand::ToggleFlyout),
        "tray-manual" => {
            let _ = super::os_services::open_url("https://risuko.app/docs");
        }
        "tray-check-updates" => bus_for_menu.send(ShellCommand::CheckForUpdates),
        "tray-task-list" => bus_for_menu.send(ShellCommand::NavigateTasks),
        "tray-preferences" => bus_for_menu.send(ShellCommand::NavigatePreferences),
        "tray-quit" => bus_for_menu.send(ShellCommand::ConfirmQuit),
        _ => {}
    }));

    let built = TrayIconBuilder::new()
        .with_id("main")
        .with_icon(base_icon.clone())
        .with_menu(Box::new(menu))
        .with_tooltip("Risuko")
        .with_icon_as_template(true)
        .with_menu_on_left_click(false)
        .build();

    match built {
        Ok(tray) => {
            cx.set_global(TrayGlobal {
                tray,
                base_icon,
                anchor,
                last_tooltip: Mutex::new("Risuko".to_string()),
                last_icon_hash: Mutex::new(0),
            });
        }
        Err(e) => {
            tracing::warn!("Tray icon setup skipped: {e}");
        }
    }
}

pub fn update_tray_labels(cx: &App, t: &I18n) {
    let Some(global) = cx.try_global::<TrayGlobal>() else {
        return;
    };
    if let Ok(menu) = build_tray_menu(t) {
        global.tray.set_menu(Some(Box::new(menu)));
    }
}

pub fn update_tray_speed(
    cx: &App,
    download_speed: u64,
    upload_speed: u64,
    show_speedometer: bool,
    t: &I18n,
) {
    let Some(global) = cx.try_global::<TrayGlobal>() else {
        return;
    };
    let tooltip = if show_speedometer && (download_speed > 0 || upload_speed > 0) {
        format!(
            "Risuko\n{}: {}/s  {}: {}/s",
            t.t("task.task-download-speed"),
            bytes_to_size(download_speed),
            t.t("task.task-upload-speed"),
            bytes_to_size(upload_speed)
        )
    } else {
        "Risuko".to_string()
    };
    if let Ok(mut last) = global.last_tooltip.lock() {
        if *last != tooltip {
            *last = tooltip.clone();
            let _ = global.tray.set_tooltip(Some(&tooltip));
        }
    }

    #[cfg(target_os = "macos")]
    {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        let active_badge = show_speedometer && (download_speed > 0 || upload_speed > 0);
        active_badge.hash(&mut hasher);
        if active_badge {
            (download_speed / 1024).hash(&mut hasher);
            (upload_speed / 1024).hash(&mut hasher);
        }
        let hash = hasher.finish();
        if let Ok(mut last_hash) = global.last_icon_hash.lock() {
            if *last_hash != hash {
                *last_hash = hash;
                if active_badge {
                    let rgba = render_speedometer_rgba(download_speed, upload_speed);
                    if let Ok(icon) = Icon::from_rgba(rgba, BADGE_WIDTH, BADGE_HEIGHT) {
                        let _ = global.tray.set_icon_with_as_template(Some(icon), true);
                    }
                } else {
                    let _ = global
                        .tray
                        .set_icon_with_as_template(Some(global.base_icon.clone()), true);
                }
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (
            &global.base_icon,
            &global.last_icon_hash,
            render_speedometer_rgba,
        );
        let _ = (BADGE_WIDTH, BADGE_HEIGHT);
        let mut _h = std::collections::hash_map::DefaultHasher::new();
        0u8.hash(&mut _h);
    }
}

pub fn last_tray_anchor(cx: &App) -> Option<TrayAnchor> {
    cx.try_global::<TrayGlobal>()
        .and_then(|g| g.anchor.lock().ok().and_then(|a| *a))
}
