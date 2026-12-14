use std::sync::{Arc, Mutex};

use risuko_core::parsers::batch_links::is_clipboard_download_candidate_with_config;
use risuko_core::RisukoCore;
use serde_json::Value;

use super::{ShellBus, ShellCommand};

const MAX_CLIPBOARD_BYTES: usize = 8 * 1024;

pub struct ClipboardWatcherHandle {
    #[cfg(target_os = "macos")]
    stop: Arc<(Mutex<bool>, std::sync::Condvar)>,
    #[cfg(target_os = "linux")]
    stop: Mutex<Option<clipboard_rs::WatcherShutdown>>,
    #[cfg(target_os = "windows")]
    hwnd: Arc<std::sync::atomic::AtomicIsize>,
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
        #[cfg(target_os = "linux")]
        {
            use clipboard_rs::{ClipboardWatcher, ClipboardWatcherContext};
            let shutdown = ClipboardWatcherContext::new().ok().and_then(|mut watcher| {
                let ch = watcher
                    .add_handler(LinuxClipboardHandler {
                        core,
                        bus,
                        last_seen,
                    })
                    .get_shutdown_channel();
                std::thread::Builder::new()
                    .name("risuko-clipboard-watch".into())
                    .spawn(move || {
                        if linux_watcher_reachable(&watcher) {
                            watcher.start_watch();
                        }
                    })
                    .ok()
                    .map(|_| ch)
            });
            Self {
                stop: Mutex::new(shutdown),
            }
        }
        #[cfg(target_os = "windows")]
        {
            let hwnd = Arc::new(std::sync::atomic::AtomicIsize::new(0));
            let hwnd_bg = hwnd.clone();
            let _ = std::thread::Builder::new()
                .name("risuko-clipboard-watch".into())
                .spawn(move || {
                    win_watch::run(core, bus, last_seen, hwnd_bg);
                });
            Self { hwnd }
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
        #[cfg(target_os = "linux")]
        {
            if let Some(ch) = self.stop.lock().ok().and_then(|mut g| g.take()) {
                ch.stop();
            }
        }
        #[cfg(target_os = "windows")]
        {
            win_watch::stop(&self.hwnd);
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

#[cfg(target_os = "linux")]
fn linux_watcher_reachable(
    watcher: &clipboard_rs::ClipboardWatcherContext<LinuxClipboardHandler>,
) -> bool {
    match watcher {
        clipboard_rs::ClipboardWatcherContext::Wayland(_) => true,
        // the X11 watcher thread panics without an X server, as in Flatpak on GNOME Wayland
        clipboard_rs::ClipboardWatcherContext::X11(_) => x11rb::connect(None).is_ok(),
    }
}

#[cfg(target_os = "linux")]
struct LinuxClipboardHandler {
    core: Arc<RisukoCore>,
    bus: ShellBus,
    last_seen: Arc<Mutex<Option<String>>>,
}

#[cfg(target_os = "linux")]
impl clipboard_rs::ClipboardHandler for LinuxClipboardHandler {
    fn on_clipboard_change(&mut self) {
        if !self.core.clipboard_watch_enabled() {
            return;
        }
        if let Some(text) = super::os_services::read_clipboard_text() {
            handle_clipboard_text(&self.core, &self.bus, &self.last_seen, &text);
        }
    }
}

#[cfg(target_os = "windows")]
mod win_watch {
    use std::ptr;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};

    use risuko_core::RisukoCore;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::DataExchange::{
        AddClipboardFormatListener, RemoveClipboardFormatListener,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        PostMessageW, PostQuitMessage, RegisterClassW, HWND_MESSAGE, MSG, WM_CLIPBOARDUPDATE,
        WM_CLOSE, WM_DESTROY, WNDCLASSW,
    };

    use super::{handle_clipboard_text, ShellBus};

    struct WatchContext {
        core: Arc<RisukoCore>,
        bus: ShellBus,
        last_seen: Arc<Mutex<Option<String>>>,
    }

    fn active_context() -> &'static Mutex<Option<WatchContext>> {
        static CTX: OnceLock<Mutex<Option<WatchContext>>> = OnceLock::new();
        CTX.get_or_init(|| Mutex::new(None))
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_CLIPBOARDUPDATE => {
                if let Ok(guard) = active_context().lock() {
                    if let Some(ctx) = guard.as_ref().filter(|c| c.core.clipboard_watch_enabled()) {
                        if let Some(text) = super::super::os_services::read_clipboard_text() {
                            handle_clipboard_text(&ctx.core, &ctx.bus, &ctx.last_seen, &text);
                        }
                    }
                }
                0
            }
            WM_CLOSE => {
                // SAFETY: hwnd is a valid window owned by this message loop thread
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                0
            }
            WM_DESTROY => {
                // SAFETY: terminates this watcher thread's message loop cleanly
                unsafe {
                    PostQuitMessage(0);
                }
                0
            }
            _ => {
                // SAFETY: forwards unhandled messages to Win32 default window procedure
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
    }

    pub(super) fn run(
        core: Arc<RisukoCore>,
        bus: ShellBus,
        last_seen: Arc<Mutex<Option<String>>>,
        hwnd_slot: Arc<AtomicIsize>,
    ) {
        if let Ok(mut guard) = active_context().lock() {
            *guard = Some(WatchContext {
                core,
                bus,
                last_seen,
            });
        }
        let class_name: Vec<u16> = "RisukoClipboardWatch\0".encode_utf16().collect();
        // SAFETY: Win32 message-only window setup and message pump on dedicated watcher thread
        unsafe {
            let hinst = GetModuleHandleW(ptr::null());
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinst,
                lpszClassName: class_name.as_ptr(),
                ..WNDCLASSW::default()
            };
            let _ = RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                class_name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                ptr::null_mut(),
                hinst,
                ptr::null(),
            );
            if hwnd.is_null() {
                return;
            }
            if AddClipboardFormatListener(hwnd) == 0 {
                let _ = DestroyWindow(hwnd);
                return;
            }
            hwnd_slot.store(hwnd as isize, Ordering::SeqCst);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                DispatchMessageW(&msg);
            }
            hwnd_slot.store(0, Ordering::SeqCst);
            let _ = RemoveClipboardFormatListener(hwnd);
        }
        if let Ok(mut guard) = active_context().lock() {
            *guard = None;
        }
    }

    pub(super) fn stop(hwnd_slot: &AtomicIsize) {
        let raw = hwnd_slot.swap(0, Ordering::SeqCst);
        if raw != 0 {
            // SAFETY: raw was stored from a valid HWND created by run()
            unsafe {
                let _ = PostMessageW(raw as HWND, WM_CLOSE, 0, 0);
            }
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
pub fn check_on_focus(core: &RisukoCore, bus: &ShellBus, gpui_text: Option<String>) {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() || !core.clipboard_watch_enabled() {
        return;
    }
    static LAST_FOCUS_SEEN: std::sync::OnceLock<Mutex<Option<String>>> = std::sync::OnceLock::new();
    let seen = LAST_FOCUS_SEEN.get_or_init(|| Mutex::new(None));
    if let Some(text) = gpui_text.or_else(super::os_services::read_clipboard_text) {
        handle_clipboard_text(core, bus, seen, &text);
    }
}

#[cfg(not(target_os = "linux"))]
pub fn check_on_focus(_core: &RisukoCore, _bus: &ShellBus, _gpui_text: Option<String>) {}

pub fn clear_prev_focus() {
    #[cfg(target_os = "macos")]
    prev_focus::clear();
}

pub fn restore_prev_focus() {
    #[cfg(target_os = "macos")]
    prev_focus::restore();
}
