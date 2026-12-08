use std::sync::{Arc, Mutex};

use risuko_core::parsers::batch_links::is_clipboard_download_candidate_with_config;
use risuko_core::RisukoCore;
use serde_json::Value;

use super::{ShellBus, ShellCommand};

const MAX_CLIPBOARD_BYTES: usize = 8 * 1024;

pub struct ClipboardWatcherHandle {
    #[cfg(target_os = "macos")]
    stop: Arc<(Mutex<bool>, std::sync::Condvar)>,
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    stop: Mutex<Option<clipboard_rs::WatcherShutdown>>,
}

impl ClipboardWatcherHandle {
    pub fn start(core: Arc<RisukoCore>, bus: ShellBus) -> Self {
        let last_seen: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        #[cfg(target_os = "macos")]
        {
            let stop = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
            let stop_bg = stop.clone();
            let last_count = macos_pasteboard_change_count().unwrap_or(0);
            let _ = std::thread::Builder::new()
                .name("risuko-clipboard-watch".into())
                .spawn(move || {
                    watch_macos(core, bus, last_seen, stop_bg, last_count);
                });
            Self { stop }
        }
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        {
            use clipboard_rs::{ClipboardWatcher, ClipboardWatcherContext};
            let shutdown = ClipboardWatcherContext::new().ok().and_then(|mut watcher| {
                let ch = watcher
                    .add_handler(NativeClipboardHandler {
                        core,
                        bus,
                        last_seen,
                    })
                    .get_shutdown_channel();
                std::thread::Builder::new()
                    .name("risuko-clipboard-watch".into())
                    .spawn(move || watcher.start_watch())
                    .ok()
                    .map(|_| ch)
            });
            Self {
                stop: Mutex::new(shutdown),
            }
        }
    }

    pub fn stop(&self) {
        #[cfg(target_os = "macos")]
        {
            let (lock, cv) = &*self.stop;
            if let Ok(mut g) = lock.lock() {
                *g = true;
                cv.notify_all();
            }
        }
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        {
            if let Ok(mut g) = self.stop.lock() {
                if let Some(ch) = g.take() {
                    ch.stop();
                }
            }
        }
    }
}

impl Drop for ClipboardWatcherHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn handle_clipboard_text(
    core: &RisukoCore,
    bus: &ShellBus,
    last_seen: &Mutex<Option<String>>,
    raw: &str,
) {
    let Ok(cfg) = core.get_config() else {
        return;
    };
    let enabled = cfg
        .get("clipboard-watch")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if !enabled {
        return;
    }
    let text = raw.trim();
    if text.is_empty() || text.len() > MAX_CLIPBOARD_BYTES {
        return;
    }
    if core.take_if_clipboard_self_write(text) {
        return;
    }
    if let Ok(mut seen) = last_seen.lock() {
        if seen.as_deref() == Some(text) {
            return;
        }
        *seen = Some(text.to_string());
    }
    let exts: Option<Vec<String>> = cfg
        .get("clipboard-watch-extensions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        });
    if !is_clipboard_download_candidate_with_config(text, exts.as_deref()) {
        return;
    }
    #[cfg(target_os = "macos")]
    remember_prev_focus();
    bus.send(ShellCommand::ShowClipPrompt(text.to_string()));
}

#[cfg(target_os = "macos")]
fn macos_pasteboard_change_count() -> Option<isize> {
    objc2::rc::autoreleasepool(|_| {
        use objc2::runtime::AnyObject;
        use objc2::{class, msg_send};
        // SAFETY: NSPasteboard generalPasteboard and changeCount are safe Objective-C messages
        unsafe {
            let pb: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
            if pb.is_null() {
                return None;
            }
            let count: isize = msg_send![pb, changeCount];
            Some(count)
        }
    })
}

#[cfg(target_os = "macos")]
fn watch_macos(
    core: Arc<RisukoCore>,
    bus: ShellBus,
    last_seen: Arc<Mutex<Option<String>>>,
    stop: Arc<(Mutex<bool>, std::sync::Condvar)>,
    mut last_count: isize,
) {
    let (lock, cv) = &*stop;
    let Ok(mut stopped) = lock.lock() else {
        return;
    };
    let mut was_enabled = core.clipboard_watch_enabled();
    while !*stopped {
        let wait_ms = if was_enabled { 500 } else { 2000 };
        let (next, _) = match cv.wait_timeout(stopped, std::time::Duration::from_millis(wait_ms)) {
            Ok(pair) => pair,
            Err(poisoned) => poisoned.into_inner(),
        };
        stopped = next;
        if *stopped {
            break;
        }
        if !core.clipboard_watch_enabled() {
            was_enabled = false;
            continue;
        }
        let Some(count) = macos_pasteboard_change_count() else {
            continue;
        };
        if !was_enabled {
            was_enabled = true;
            last_count = count;
            continue;
        }
        if count != last_count {
            last_count = count;
            let text = objc2::rc::autoreleasepool(|_| super::os_services::read_clipboard_text());
            if let Some(text) = text {
                handle_clipboard_text(&core, &bus, &last_seen, &text);
            }
        }
    }
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
struct NativeClipboardHandler {
    core: Arc<RisukoCore>,
    bus: ShellBus,
    last_seen: Arc<Mutex<Option<String>>>,
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
impl clipboard_rs::ClipboardHandler for NativeClipboardHandler {
    fn on_clipboard_change(&mut self) {
        if !self.core.clipboard_watch_enabled() {
            return;
        }
        if let Some(text) = super::os_services::read_clipboard_text() {
            handle_clipboard_text(&self.core, &self.bus, &self.last_seen, &text);
        }
    }
}

#[cfg(target_os = "macos")]
mod prev_focus {
    use std::sync::atomic::{AtomicI32, Ordering};

    static PREV_APP_PID: AtomicI32 = AtomicI32::new(0);

    pub fn remember() {
        objc2::rc::autoreleasepool(|_| {
            use objc2_app_kit::NSWorkspace;
            let self_pid = std::process::id() as i32;
            if let Some(pid) = NSWorkspace::sharedWorkspace()
                .frontmostApplication()
                .map(|a| a.processIdentifier())
                .filter(|&p| p != self_pid && p > 0)
            {
                PREV_APP_PID.store(pid, Ordering::SeqCst);
            }
        });
    }

    pub fn restore() {
        let pid = PREV_APP_PID.swap(0, Ordering::SeqCst);
        if pid == 0 {
            return;
        }
        objc2::rc::autoreleasepool(|_| {
            use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication};
            if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
                app.activateWithOptions(NSApplicationActivationOptions::empty());
            }
        });
    }
    pub fn clear() {
        PREV_APP_PID.store(0, Ordering::SeqCst);
    }
}

#[cfg(target_os = "macos")]
pub fn remember_prev_focus() {
    prev_focus::remember();
}

#[cfg(target_os = "linux")]
pub fn check_on_focus(core: &RisukoCore, bus: &ShellBus) {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() || !core.clipboard_watch_enabled() {
        return;
    }
    static LAST_FOCUS_SEEN: std::sync::OnceLock<Mutex<Option<String>>> = std::sync::OnceLock::new();
    let seen = LAST_FOCUS_SEEN.get_or_init(|| Mutex::new(None));
    if let Some(text) = super::os_services::read_clipboard_text() {
        handle_clipboard_text(core, bus, seen, &text);
    }
}

#[cfg(not(target_os = "linux"))]
pub fn check_on_focus(_core: &RisukoCore, _bus: &ShellBus) {}

pub fn clear_prev_focus() {
    #[cfg(target_os = "macos")]
    prev_focus::clear();
}

pub fn restore_prev_focus() {
    #[cfg(target_os = "macos")]
    prev_focus::restore();
}
