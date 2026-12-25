#[cfg(not(target_os = "macos"))]
use std::sync::{Arc, Mutex};

use gpui_kit::{App, Global};
use risuko_core::i18n::I18n;
use risuko_core::policies::StatUpdate;
use risuko_core::utils::format::format_speed_precision;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use super::os_services::updates_via_package_manager;
#[cfg(not(target_os = "macos"))]
use super::popup::placement::Area;
#[cfg(target_os = "macos")]
use super::speedometer;
use super::{app_menu, Command, Outside, Place};
use crate::ui::shared::{i18n, prefs};

#[cfg(not(target_os = "macos"))]
const TRAY_PNG: &[u8] = include_bytes!("../../../icons/32x32.png");

#[derive(Debug, Clone, PartialEq, Default)]
struct Shown {
    // Down and up as the user reads them, None while they are switched off
    speeds: Option<(String, String)>,
    is_active: bool,
}

struct Tray {
    icon: TrayIcon,
    #[cfg(not(target_os = "macos"))]
    anchor: Arc<Mutex<Option<Area>>>,
    speed: (u64, u64),
    is_active: bool,
    shown: Option<Shown>,
    #[cfg(target_os = "macos")]
    speed_width: u32,
}

impl Global for Tray {}

#[cfg(target_os = "macos")]
fn still_icon(is_active: bool) -> Result<Icon, String> {
    let drawn = speedometer::still(is_active)?;
    Icon::from_rgba(drawn.rgba, drawn.width, drawn.height).map_err(|e| e.to_string())
}

#[cfg(not(target_os = "macos"))]
fn still_icon(_: bool) -> Result<Icon, String> {
    let img = image::load_from_memory(TRAY_PNG)
        .map_err(|e| e.to_string())?
        .into_rgba8();
    let (w, h) = img.dimensions();
    Icon::from_rgba(img.into_raw(), w, h).map_err(|e| e.to_string())
}

type Entry = (&'static str, Command);

// None is a line. The text key is also the id of the item
const ENTRIES: &[Option<Entry>] = &[
    Some(("task.new-task", Command::NewTask(None))),
    Some(("task.open-file", Command::PickFiles)),
    None,
    Some(("app.show", Command::ShowMain)),
    Some(("app.quick-panel", Command::ToggleFlyout)),
    Some(("help.manual", Command::Visit(app_menu::MANUAL))),
    Some(("app.check-for-updates", Command::CheckForUpdates)),
    None,
    Some(("app.task-list", Command::Go(Place::Tasks))),
    Some(("app.preferences", Command::Go(Place::Settings))),
    None,
    Some(("app.quit", Command::Quit)),
];

fn entries(has_updates: bool) -> impl Iterator<Item = Option<&'static Entry>> {
    let is_offered = move |entry: &Option<&Entry>| {
        has_updates || !matches!(entry, Some((_, Command::CheckForUpdates)))
    };
    ENTRIES.iter().map(Option::as_ref).filter(is_offered)
}

fn command_of(id: &str) -> Option<Command> {
    let entry = ENTRIES.iter().flatten().find(|(key, _)| *key == id)?;
    Some(entry.1.clone())
}

fn menu(t: &I18n) -> Menu {
    let menu = Menu::new();
    for entry in entries(!updates_via_package_manager()) {
        let added = match entry {
            Some((key, _)) => menu.append(&MenuItem::with_id(*key, t.t(key), true, None)),
            None => menu.append(&PredefinedMenuItem::separator()),
        };
        if let Err(err) = added {
            tracing::warn!("Tray menu item skipped: {err}");
        }
    }
    menu
}

#[cfg(not(target_os = "macos"))]
fn anchor_of(event: &TrayIconEvent) -> Option<Area> {
    let (TrayIconEvent::Click { rect, position, .. }
    | TrayIconEvent::DoubleClick { rect, position, .. }
    | TrayIconEvent::Enter { rect, position, .. }
    | TrayIconEvent::Move { rect, position, .. }
    | TrayIconEvent::Leave { rect, position, .. }) = event
    else {
        return None;
    };
    if rect.size.width > 0 || rect.size.height > 0 {
        let (width, height) = (rect.size.width, rect.size.height);
        return Some(Area::new(
            rect.position.x,
            rect.position.y,
            f64::from(width),
            f64::from(height),
        ));
    }
    // ksni leaves rect empty and puts click coordinates in position
    let is_known = position.x > 0.0 || position.y > 0.0;
    is_known.then(|| Area::new(position.x, position.y, 1.0, 1.0))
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
    let anchor: Arc<Mutex<Option<Area>>> = Arc::default();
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
    let drawn = match &next.speeds {
        Some((down, up)) => {
            let held = if tray.speed == (0, 0) {
                0
            } else {
                tray.speed_width
            };
            let drawn = speedometer::with_speeds(down, up, next.is_active, held);
            if let Ok(drawn) = &drawn {
                tray.speed_width = drawn.text_width;
            }
            drawn
        }
        None => speedometer::still(next.is_active),
    };
    let icon = drawn.and_then(|drawn| {
        Icon::from_rgba(drawn.rgba, drawn.width, drawn.height).map_err(|e| e.to_string())
    });
    match icon {
        Ok(icon) => {
            let _ = tray.icon.set_icon_with_as_template(Some(icon), true);
        }
        Err(err) => tracing::warn!("Tray icon not drawn: {err}"),
    }
}

#[cfg(target_os = "macos")]
pub fn icon(cx: &App) -> Option<&TrayIcon> {
    cx.try_global::<Tray>().map(|tray| &tray.icon)
}

#[cfg(not(target_os = "macos"))]
pub fn last_anchor(cx: &App) -> Option<Area> {
    let tray = cx.try_global::<Tray>()?;
    tray.anchor.lock().ok().and_then(|anchor| *anchor)
}

#[cfg(test)]
mod tests {
    use super::{command_of, entries};
    use crate::shell::Command;

    #[test]
    fn the_menu_offers_updates_only_where_risuko_updates_itself() {
        let offered = |has_updates| {
            let found = entries(has_updates).flatten();
            found
                .filter(|(_, command)| *command == Command::CheckForUpdates)
                .count()
        };
        assert_eq!((offered(true), offered(false)), (1, 0));
        for (key, command) in entries(true).flatten() {
            assert_eq!(command_of(key).as_ref(), Some(command));
        }
    }
}
