#[cfg(target_os = "macos")]
use std::cell::Cell;
#[cfg(target_os = "macos")]
use std::hash::{Hash, Hasher};
#[cfg(not(target_os = "macos"))]
use std::sync::Arc;
use std::sync::Mutex;

use gpui_kit::{App, Global};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::format_speed_precision;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use super::os_services::updates_via_package_manager;
#[cfg(target_os = "macos")]
use super::speedometer::{render_speedometer_rgba, render_tray_template_rgba, speed_text_width};
use super::{ShellBus, ShellCommand};

#[cfg(not(target_os = "macos"))]
const TRAY_PNG: &[u8] = include_bytes!("../../../icons/32x32.png");

#[cfg(not(target_os = "macos"))]
#[derive(Clone, Copy, Debug)]
pub struct TrayAnchor {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug)]
pub struct MacPopupAnchor {
    pub display_id: u32,
    pub work: (f64, f64, f64, f64),
    pub icon: Option<(f64, f64, f64, f64)>,
}

pub struct TrayGlobal {
    tray: TrayIcon,
    #[cfg(target_os = "macos")]
    base_icon: Icon,
    #[cfg(target_os = "macos")]
    active_icon: Icon,
    #[cfg(not(target_os = "macos"))]
    anchor: Arc<Mutex<Option<TrayAnchor>>>,
    last_tooltip: Mutex<String>,
    last_speeds: Mutex<(u64, u64, bool)>,
    #[cfg(target_os = "macos")]
    last_icon_hash: Mutex<u64>,
    #[cfg(target_os = "macos")]
    speed_text_width: Cell<u32>,
}

impl Global for TrayGlobal {}

#[cfg(target_os = "macos")]
fn decode_base_icon(active: bool) -> Result<Icon, String> {
    let (rgba, w, h) = render_tray_template_rgba(active)?;
    Icon::from_rgba(rgba, w, h).map_err(|e| e.to_string())
}

#[cfg(not(target_os = "macos"))]
fn decode_base_icon(_active: bool) -> Result<Icon, String> {
    let img = image::load_from_memory(TRAY_PNG)
        .map_err(|e| e.to_string())?
        .into_rgba8();
    let (w, h) = img.dimensions();
    Icon::from_rgba(img.into_raw(), w, h).map_err(|e| e.to_string())
}

fn build_tray_menu(t: &I18n) -> Menu {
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
    menu
}

pub fn init_tray(cx: &mut App, bus: ShellBus, t: &I18n, show_speedometer: bool) {
    let Ok(base_icon) = decode_base_icon(false) else {
        tracing::warn!("Failed to decode tray icon");
        return;
    };
    #[cfg(target_os = "macos")]
    let active_icon = decode_base_icon(true).unwrap_or_else(|_| base_icon.clone());
    let menu = build_tray_menu(t);
    #[cfg(not(target_os = "macos"))]
    let anchor: Arc<Mutex<Option<TrayAnchor>>> = Arc::new(Mutex::new(None));
    #[cfg(not(target_os = "macos"))]
    let anchor_for_ev = anchor.clone();
    let bus_for_tray = bus.clone();

    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        #[cfg(not(target_os = "macos"))]
        if let TrayIconEvent::Click { rect, position, .. }
        | TrayIconEvent::DoubleClick { rect, position, .. }
        | TrayIconEvent::Enter { rect, position, .. }
        | TrayIconEvent::Move { rect, position, .. }
        | TrayIconEvent::Leave { rect, position, .. } = &event
        {
            let next_anchor = if rect.size.width > 0 || rect.size.height > 0 {
                Some(TrayAnchor {
                    x: rect.position.x,
                    y: rect.position.y,
                    width: f64::from(rect.size.width),
                    height: f64::from(rect.size.height),
                })
            } else if position.x > 0.0 || position.y > 0.0 {
                // ksni leaves rect empty and puts click coordinates in position
                Some(TrayAnchor {
                    x: position.x,
                    y: position.y,
                    width: 1.0,
                    height: 1.0,
                })
            } else {
                None
            };
            if let Ok(mut slot) = anchor_for_ev.lock() {
                *slot = next_anchor;
            }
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
            super::os_services::open_url_detached("https://risuko.app/docs");
        }
        "tray-check-updates" => bus_for_menu.send(ShellCommand::CheckForUpdates),
        "tray-task-list" => bus_for_menu.send(ShellCommand::NavigateTasks),
        "tray-preferences" => bus_for_menu.send(ShellCommand::NavigatePreferences),
        "tray-quit" => bus_for_menu.send(ShellCommand::ConfirmQuit),
        _ => {}
    }));

    #[cfg(target_os = "macos")]
    let initial_icon = if show_speedometer {
        let (rgba, w, h) = render_speedometer_rgba(0, 0, false, speed_text_width(0, 0, 0));
        Icon::from_rgba(rgba, w, h).unwrap_or_else(|_| base_icon.clone())
    } else {
        base_icon.clone()
    };
    #[cfg(not(target_os = "macos"))]
    let initial_icon = {
        let _ = show_speedometer;
        base_icon
    };

    let app_title = localized_app_name(t);
    let built = TrayIconBuilder::new()
        .with_id("main")
        .with_icon(initial_icon)
        .with_menu(Box::new(menu))
        .with_tooltip(&app_title)
        .with_icon_as_template(cfg!(target_os = "macos"))
        .with_menu_on_left_click(false)
        .build();

    match built {
        Ok(tray) => {
            cx.set_global(TrayGlobal {
                tray,
                #[cfg(target_os = "macos")]
                base_icon,
                #[cfg(target_os = "macos")]
                active_icon,
                #[cfg(not(target_os = "macos"))]
                anchor,
                last_tooltip: Mutex::new(app_title),
                last_speeds: Mutex::new((0, 0, false)),
                #[cfg(target_os = "macos")]
                last_icon_hash: Mutex::new(0),
                #[cfg(target_os = "macos")]
                speed_text_width: Cell::new(0),
            });
            update_tray_speed(cx, 0, 0, false, show_speedometer, t);
        }
        Err(e) => tracing::warn!("Tray icon setup skipped: {e}"),
    }
}

fn localized_app_name(t: &I18n) -> String {
    let name = t.t("menu.app");
    if name.trim().is_empty() || name == "menu.app" {
        "Risuko".to_string()
    } else {
        name
    }
}

pub fn set_tray_visible(cx: &App) {
    let Some(global) = cx.try_global::<TrayGlobal>() else {
        return;
    };
    let _ = global.tray.set_visible(true);
}

pub fn refresh_tray_preferences(cx: &App, show_speedometer: bool, t: &I18n) {
    set_tray_visible(cx);
    update_tray_labels(cx, t);
    let (dl, ul, active) = cx
        .try_global::<TrayGlobal>()
        .and_then(|g| g.last_speeds.lock().ok().map(|s| *s))
        .unwrap_or((0, 0, false));
    update_tray_speed(cx, dl, ul, active, show_speedometer, t);
}

pub fn update_tray_labels(cx: &App, t: &I18n) {
    let Some(global) = cx.try_global::<TrayGlobal>() else {
        return;
    };
    global.tray.set_menu(Some(Box::new(build_tray_menu(t))));
}

pub fn update_tray_speed(
    cx: &App,
    download_speed: u64,
    upload_speed: u64,
    active: bool,
    show_speedometer: bool,
    t: &I18n,
) {
    let Some(global) = cx.try_global::<TrayGlobal>() else {
        return;
    };
    if let Ok(mut speeds) = global.last_speeds.lock() {
        *speeds = (download_speed, upload_speed, active);
    }
    let app_name = localized_app_name(t);
    let dl_str = format_speed_precision(download_speed, 1);
    let ul_str = format_speed_precision(upload_speed, 1);
    let tooltip = if show_speedometer && (download_speed > 0 || upload_speed > 0) {
        format!(
            "{app_name}\n{}: {dl_str}  {}: {ul_str}",
            t.t("task.task-download-speed"),
            t.t("task.task-upload-speed"),
        )
    } else {
        app_name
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
        show_speedometer.hash(&mut hasher);
        active.hash(&mut hasher);
        if show_speedometer {
            dl_str.hash(&mut hasher);
            ul_str.hash(&mut hasher);
        }
        let hash = hasher.finish();
        if let Ok(mut last_hash) = global.last_icon_hash.lock() {
            if *last_hash != hash {
                *last_hash = hash;
                if show_speedometer {
                    let text_w = speed_text_width(
                        download_speed,
                        upload_speed,
                        global.speed_text_width.get(),
                    );
                    global.speed_text_width.set(text_w);
                    let (rgba, w, h) =
                        render_speedometer_rgba(download_speed, upload_speed, active, text_w);
                    if let Ok(icon) = Icon::from_rgba(rgba, w, h) {
                        let _ = global.tray.set_icon_with_as_template(Some(icon), true);
                    }
                } else {
                    let icon = if active {
                        global.active_icon.clone()
                    } else {
                        global.base_icon.clone()
                    };
                    let _ = global.tray.set_icon_with_as_template(Some(icon), true);
                }
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn last_tray_anchor(cx: &App) -> Option<TrayAnchor> {
    cx.try_global::<TrayGlobal>()
        .and_then(|g| g.anchor.lock().ok().and_then(|a| *a))
}

#[cfg(target_os = "macos")]
pub fn macos_popup_screen_and_anchor(cx: &App) -> Option<MacPopupAnchor> {
    use objc2::encode::{Encode, Encoding};
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MacPoint {
        x: f64,
        y: f64,
    }
    // SAFETY: matches 64-bit macOS CGPoint layout and Objective-C encoding
    unsafe impl Encode for MacPoint {
        const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MacSize {
        width: f64,
        height: f64,
    }
    // SAFETY: matches 64-bit macOS CGSize layout and Objective-C encoding
    unsafe impl Encode for MacSize {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MacRect {
        origin: MacPoint,
        size: MacSize,
    }
    // SAFETY: matches 64-bit macOS CGRect layout and Objective-C encoding
    unsafe impl Encode for MacRect {
        const ENCODING: Encoding =
            Encoding::Struct("CGRect", &[MacPoint::ENCODING, MacSize::ENCODING]);
    }

    // SAFETY: called on the AppKit main thread inside GPUI callbacks
    unsafe {
        let mut icon_frame: Option<MacRect> = None;
        let mut screen: *mut AnyObject = std::ptr::null_mut();

        if let Some(status_item) = cx
            .try_global::<TrayGlobal>()
            .and_then(|g| g.tray.ns_status_item())
        {
            let button: *mut AnyObject = msg_send![&*status_item, button];
            if !button.is_null() {
                let btn_window: *mut AnyObject = msg_send![button, window];
                if !btn_window.is_null() {
                    let frame: MacRect = msg_send![btn_window, frame];
                    let win_screen: *mut AnyObject = msg_send![btn_window, screen];
                    icon_frame = Some(frame);
                    screen = win_screen;
                }
            }
        }

        if screen.is_null() {
            screen = msg_send![class!(NSScreen), mainScreen];
        }
        if screen.is_null() {
            let screens: *mut AnyObject = msg_send![class!(NSScreen), screens];
            if !screens.is_null() {
                screen = msg_send![screens, firstObject];
            }
        }
        if screen.is_null() {
            return None;
        }

        let screen_frame: MacRect = msg_send![screen, frame];
        let visible_frame: MacRect = msg_send![screen, visibleFrame];

        let desc: *mut AnyObject = msg_send![screen, deviceDescription];
        let key: *mut AnyObject = msg_send![
            class!(NSString),
            stringWithUTF8String: c"NSScreenNumber".as_ptr()
        ];
        let num_obj: *mut AnyObject = if !desc.is_null() && !key.is_null() {
            msg_send![desc, objectForKey: key]
        } else {
            std::ptr::null_mut()
        };
        let display_id: u32 = if !num_obj.is_null() {
            msg_send![num_obj, unsignedIntValue]
        } else {
            0
        };

        let screen_top = screen_frame.origin.y + screen_frame.size.height;
        let wa_x = visible_frame.origin.x - screen_frame.origin.x;
        let wa_y = screen_top - (visible_frame.origin.y + visible_frame.size.height);
        let work = (
            wa_x,
            wa_y,
            visible_frame.size.width,
            visible_frame.size.height,
        );

        let icon = icon_frame.and_then(|f| {
            let on_screen = f.size.width > 0.0
                && f.size.height > 0.0
                && f.origin.x >= screen_frame.origin.x
                && (f.origin.x + f.size.width)
                    <= (screen_frame.origin.x + screen_frame.size.width + 1.0);
            if !on_screen {
                return None;
            }
            let ix = f.origin.x - screen_frame.origin.x;
            let iy = screen_top - (f.origin.y + f.size.height);
            Some((ix, iy, f.size.width, f.size.height))
        });

        Some(MacPopupAnchor {
            display_id,
            work,
            icon,
        })
    }
}
