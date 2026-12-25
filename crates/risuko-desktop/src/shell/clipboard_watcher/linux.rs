use std::sync::{Mutex, PoisonError};

use clipboard_rs::{
    Clipboard as _, ClipboardContext, ClipboardHandler, ClipboardWatcher as _,
    ClipboardWatcherContext,
};
use gpui_kit::App;
use wl_clipboard_rs::{paste::Seat, watch};

use super::{follow_selection, watcher, Offers};

pub struct Running;

fn read_text() -> Option<String> {
    static READER: Mutex<Option<ClipboardContext>> = Mutex::new(None);
    let mut reader = READER.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(text) = reader.as_ref().and_then(|reader| reader.get_text().ok()) {
        return Some(text);
    }
    // the connection may have been lost
    *reader = ClipboardContext::new().ok();
    reader.as_ref()?.get_text().ok()
}

fn read_if_wanted(offers: &Offers) -> Option<String> {
    let is_wanted = offers.core.clipboard_watch_enabled();
    is_wanted.then(read_text).flatten()
}

struct Handler(Offers);

impl ClipboardHandler for Handler {
    fn on_clipboard_change(&mut self) {
        if let Some(text) = read_if_wanted(&self.0) {
            self.0.offer(&text);
        }
    }
}

pub fn start(offers: Offers) -> Running {
    let spawned = std::thread::Builder::new()
        .name("risuko-clipboard-watch".into())
        .spawn(move || {
            match watch::Watcher::new(watch::ClipboardType::Regular, Seat::Unspecified) {
                Ok(events) => follow_wayland(events, &offers),
                Err(_) => follow_other(offers),
            }
        });
    if let Err(err) = spawned {
        tracing::warn!("Clipboard watch unavailable: {err}");
    }
    Running
}

fn follow_wayland(mut events: watch::Watcher, offers: &Offers) {
    follow_selection(
        || match events.next_event() {
            Ok(event) => event.is_some(),
            Err(err) => {
                tracing::warn!("Clipboard watch stopped: {err}");
                false
            }
        },
        || read_if_wanted(offers),
        |text| offers.offer(text),
    );
}

fn follow_other(offers: Offers) {
    let Ok(mut watcher) = ClipboardWatcherContext::new() else {
        return;
    };
    // the X11 watcher panics without an X server, as in Flatpak on GNOME Wayland
    let is_reachable = match &watcher {
        ClipboardWatcherContext::Wayland(_) => true,
        ClipboardWatcherContext::X11(_) => x11rb::connect(None).is_ok(),
    };
    if is_reachable {
        watcher.add_handler(Handler(offers));
        watcher.start_watch();
    }
}

// Compositors without data control show the clipboard only to the focused window
pub fn check_on_focus(cx: &mut App) {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    let offers = watcher(cx).offers.clone();
    if !offers.core.clipboard_watch_enabled() {
        return;
    }
    let shown = cx.read_from_clipboard().and_then(|item| item.text());
    if let Some(text) = shown.or_else(read_text) {
        offers.offer(&text);
    }
}
