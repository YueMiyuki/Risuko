use gpui_kit::{App, DisplayId};
use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_foundation::{ns_string, NSNumber, NSRect};

use super::placement::{work_of, Area, Surroundings};
use crate::shell::tray;

// Asked from AppKit, which knows the screen of the status item
pub(super) fn surroundings(cx: &App) -> Surroundings {
    let primary = cx.primary_display();
    let primary_id = primary.as_ref().map(|d| d.id());
    let Some((id, work, icon)) = icon_and_screen(cx) else {
        return Surroundings {
            display: primary_id,
            work: work_of(primary.as_ref()),
            icon: None,
        };
    };
    let known = id.filter(|id| cx.displays().iter().any(|d| d.id() == *id));
    Surroundings {
        display: known.or(primary_id),
        work,
        icon,
    }
}

fn icon_and_screen(cx: &App) -> Option<(Option<DisplayId>, Area, Option<Area>)> {
    let main = MainThreadMarker::new()?;
    let button = tray::icon(cx).and_then(|icon| icon.ns_status_item()?.button(main));
    let item = button.and_then(|button| button.window());
    let screen = item.as_ref().and_then(|item| item.screen());
    let screen = screen
        .or_else(|| NSScreen::mainScreen(main))
        .or_else(|| NSScreen::screens(main).firstObject())?;
    let number = screen
        .deviceDescription()
        .objectForKey(ns_string!("NSScreenNumber"))
        .and_then(|number| number.downcast::<NSNumber>().ok());
    let id = number.map(|number| DisplayId::new(u64::from(number.unsignedIntValue())));

    // AppKit counts from the bottom of the screen
    let bounds = screen.frame();
    let top = bounds.origin.y + bounds.size.height;
    let area = |rect: NSRect| {
        let (origin, size) = (rect.origin, rect.size);
        let from_top = top - (origin.y + size.height);
        Area::new(
            origin.x - bounds.origin.x,
            from_top,
            size.width,
            size.height,
        )
    };
    let icon = item.map(|item| area(item.frame())).filter(|icon| {
        let end = icon.x + icon.width;
        icon.width > 0. && icon.height > 0. && icon.x >= 0. && end <= bounds.size.width + 1.
    });
    Some((id, area(screen.visibleFrame()), icon))
}
