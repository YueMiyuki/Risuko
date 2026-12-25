use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

use objc2::rc::autoreleasepool;
use objc2_app_kit::{
    NSApplicationActivationOptions, NSPasteboard, NSPasteboardTypeString, NSRunningApplication,
    NSWorkspace,
};

use super::Offers;

const LOOK_EVERY: Duration = Duration::from_millis(500);

// Dropping it ends the thread
pub type Running = Sender<()>;

fn change_count() -> isize {
    autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount())
}

fn read_text() -> Option<String> {
    autoreleasepool(|_| {
        // SAFETY: NSPasteboardTypeString is a static AppKit NSString constant
        let kind = unsafe { NSPasteboardTypeString };
        let text = NSPasteboard::generalPasteboard().stringForType(kind);
        text.map(|text| text.to_string())
    })
}

pub fn start(offers: Offers) -> Running {
    let (stop, stopped) = mpsc::channel();
    // what was copied before is not offered
    let mut seen = change_count();
    let watch = move || {
        while stopped.recv_timeout(LOOK_EVERY) == Err(RecvTimeoutError::Timeout) {
            let count = change_count();
            if count != seen {
                seen = count;
                if let Some(text) = read_text() {
                    offers.offer(&text);
                }
            }
        }
    };
    let spawned = std::thread::Builder::new()
        .name("risuko-clipboard-watch".into())
        .spawn(watch);
    if let Err(err) = spawned {
        tracing::warn!("Clipboard watch unavailable: {err}");
    }
    stop
}

// The app to go back to when the prompt is dismissed
static FRONT_APP: AtomicI32 = AtomicI32::new(0);

pub fn remember_front_app() {
    autoreleasepool(|_| {
        let own = std::process::id() as i32;
        let front = NSWorkspace::sharedWorkspace().frontmostApplication();
        if let Some(pid) = front.map(|app| app.processIdentifier()) {
            if pid > 0 && pid != own {
                FRONT_APP.store(pid, Ordering::SeqCst);
            }
        }
    });
}

pub fn forget_front_app() {
    FRONT_APP.store(0, Ordering::SeqCst);
}

pub fn return_to_front_app() {
    let pid = FRONT_APP.swap(0, Ordering::SeqCst);
    if pid == 0 {
        return;
    }
    autoreleasepool(|_| {
        if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
            app.activateWithOptions(NSApplicationActivationOptions::empty());
        }
    });
}
