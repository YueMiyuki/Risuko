#[cfg(not(target_os = "macos"))]
use std::sync::{Arc, Mutex};

use gpui_kit::{App, Global};
use risuko_core::i18n::I18n;
use risuko_core::policies::StatUpdate;
use risuko_core::utils::format::format_speed_precision;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use super::os_services::updates_via_package_manager;
#[cfg(target_os = "macos")]
use super::speedometer::{render_speedometer_rgba, render_tray_template_rgba, speed_text_width};
use super::{app_menu, Command, Outside, Place};
use crate::ui::shared::{i18n, prefs};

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

#[derive(Debug, Clone, PartialEq, Default)]
struct Shown {
    // Down and up as the user reads them, None while they are switched off
    speeds: Option<(String, String)>,
    is_active: bool,
}

struct Tray {
    icon: TrayIcon,
    #[cfg(not(target_os = "macos"))]
    anchor: Arc<Mutex<Option<TrayAnchor>>>,
    speed: (u64, u64),
    is_active: bool,
    shown: Option<Shown>,
    #[cfg(target_os = "macos")]
    speed_width: u32,
}

impl Global for Tray {}

#[cfg(target_os = "macos")]
fn still_icon(is_active: bool) -> Result<Icon, String> {
    let (rgba, w, h) = render_tray_template_rgba(is_active)?;
    Icon::from_rgba(rgba, w, h).map_err(|e| e.to_string())
}

#[cfg(not(target_os = "macos"))]
fn still_icon(_: bool) -> Result<Icon, String> {
    let img = image::load_from_memory(TRAY_PNG)
        .map_err(|e| e.to_string())?
        .into_rgba8();
    let (w, h) = img.dimensions();
    Icon::from_rgba(img.into_raw(), w, h).map_err(|e| e.to_string())
}

fn command_of(id: &str) -> Option<Command> {
    Some(match id {
        "new-task" => Command::NewTask(None),
        "open-file" => Command::PickFiles,
        "show" => Command::ShowMain,
        "quick-panel" => Command::ToggleFlyout,
        "manual" => Command::Visit(app_menu::MANUAL),
        "updates" => Command::CheckForUpdates,
        "tasks" => Command::Go(Place::Tasks),
        "settings" => Command::Go(Place::Settings),
        "quit" => Command::Quit,
        _ => return None,
    })
}

fn menu(t: &I18n) -> Menu {
    let menu = Menu::new();
    let item = |id: &str, key: &str| MenuItem::with_id(id, t.t(key), true, None);
    let line = PredefinedMenuItem::separator;
    let _ = menu.append_items(&[
        &item("new-task", "task.new-task"),
        &item("open-file", "task.open-file"),
        &line(),
        &item("show", "app.show"),
        &item("quick-panel", "app.quick-panel"),
        &item("manual", "help.manual"),
    ]);
    if !updates_via_package_manager() {
        let _ = menu.append(&item("updates", "app.check-for-updates"));
    }
    let _ = menu.append_items(&[
        &line(),
        &item("tasks", "app.task-list"),
        &item("settings", "app.preferences"),
        &line(),
        &item("quit", "app.quit"),
    ]);
    menu
}

#[cfg(not(target_os = "macos"))]
fn anchor_of(event: &TrayIconEvent) -> Option<TrayAnchor> {
    let (TrayIconEvent::Click { rect, position, .. }
    | TrayIconEvent::DoubleClick { rect, position, .. }
    | TrayIconEvent::Enter { rect, position, .. }
    | TrayIconEvent::Move { rect, position, .. }
    | TrayIconEvent::Leave { rect, position, .. }) = event
    else {
        return None;
    };
    if rect.size.width > 0 || rect.size.height > 0 {
        return Some(TrayAnchor {
            x: rect.position.x,
            y: rect.position.y,
            width: f64::from(rect.size.width),
            height: f64::from(rect.size.height),
        });
    }
    // ksni leaves rect empty and puts click coordinates in position
    (position.x > 0.0 || position.y > 0.0).then_some(TrayAnchor {
        x: position.x,
        y: position.y,
        width: 1.0,
        height: 1.0,
    })
}

pub fn install(cx: &mut App) {
    let outside = cx.global::<Outside>().clone();
    let on_menu = outside.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        if let Some(command) = command_of(event.id().as_ref()) {
            on_menu.send(command);
        }
    }));
    #[cfg(not(target_os = "macos"))]
    let anchor: Arc<Mutex<Option<TrayAnchor>>> = Arc::default();
    #[cfg(not(target_os = "macos"))]
    let last_anchor = anchor.clone();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        #[cfg(not(target_os = "macos"))]
        if let Ok(mut slot) = last_anchor.lock() {
            *slot = anchor_of(&event);
        }
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            outside.send(Command::ToggleFlyout);
        }
    }));

    let built = still_icon(false).and_then(|icon| {
        TrayIconBuilder::new()
            .with_id("main")
            .with_icon(icon)
            .with_icon_as_template(cfg!(target_os = "macos"))
            .with_menu_on_left_click(false)
            .build()
            .map_err(|e| e.to_string())
    });
    match built {
        Ok(icon) => {
            cx.set_global(Tray {
                icon,
                #[cfg(not(target_os = "macos"))]
                anchor,
                speed: (0, 0),
                is_active: false,
                shown: None,
                #[cfg(target_os = "macos")]
                speed_width: 0,
            });
            update(cx);
        }
        Err(err) => tracing::warn!("Tray icon setup skipped: {err}"),
    }
}

pub fn update(cx: &mut App) {
    if !cx.has_global::<Tray>() {
        return;
    }
    let menu = menu(&i18n(cx));
    let tray = cx.global_mut::<Tray>();
    tray.icon.set_menu(Some(Box::new(menu)));
    tray.shown = None;
    draw(cx);
}

pub fn show_speed(stat: &StatUpdate, cx: &mut App) {
    if !cx.has_global::<Tray>() {
        return;
    }
    let tray = cx.global_mut::<Tray>();
    tray.speed = (stat.download_speed, stat.upload_speed);
    tray.is_active = stat.counts.active > 0;
    draw(cx);
}

fn draw(cx: &mut App) {
    let shows_speed = prefs(cx).on("tray-speedometer");
    let (down, up) = cx.global::<Tray>().speed;
    let next = Shown {
        speeds: shows_speed.then(|| {
            (
                format_speed_precision(down, 1),
                format_speed_precision(up, 1),
            )
        }),
        is_active: cx.global::<Tray>().is_active,
    };
    if cx.global::<Tray>().shown.as_ref() == Some(&next) {
        return;
    }
    let t = i18n(cx);
    let name = t.t("menu.app");
    let tip = match &next.speeds {
        Some((d, u)) if down > 0 || up > 0 => format!(
            "{name}\n{}: {d}  {}: {u}",
            t.t("task.task-download-speed"),
            t.t("task.task-upload-speed"),
        ),
        Some(_) | None => name,
    };
    let tray = cx.global_mut::<Tray>();
    let _ = tray.icon.set_tooltip(Some(tip));
    #[cfg(target_os = "macos")]
    draw_icon(tray, &next);
    tray.shown = Some(next);
}

#[cfg(target_os = "macos")]
fn draw_icon(tray: &mut Tray, next: &Shown) {
    let icon = if next.speeds.is_some() {
        let (down, up) = tray.speed;
        tray.speed_width = speed_text_width(down, up, tray.speed_width);
        let (rgba, w, h) = render_speedometer_rgba(down, up, next.is_active, tray.speed_width);
        Icon::from_rgba(rgba, w, h).map_err(|e| e.to_string())
    } else {
        still_icon(next.is_active)
    };
    if let Ok(icon) = icon {
        let _ = tray.icon.set_icon_with_as_template(Some(icon), true);
    }
}

#[cfg(not(target_os = "macos"))]
pub fn last_tray_anchor(cx: &App) -> Option<TrayAnchor> {
    cx.try_global::<Tray>()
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
            .try_global::<Tray>()
            .and_then(|g| g.icon.ns_status_item())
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
