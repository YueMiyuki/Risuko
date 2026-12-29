use gpui_kit::App;

// On the Dock icon or the taskbar button, Linux has no place that every desktop shows
pub fn show_progress(progress: Option<f64>, cx: &mut App) {
    let percent = progress.map(|part| (part.clamp(0.0, 1.0) * 100.0).round() as u64);
    system::show(percent, cx);
}

#[cfg(target_os = "macos")]
mod system {
    use std::sync::atomic::{AtomicU64, Ordering};

    use gpui_kit::App;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_app_kit::NSApplication;

    pub fn show(percent: Option<u64>, _: &mut App) {
        const NONE: u64 = u64::MAX;
        static SHOWN: AtomicU64 = AtomicU64::new(NONE);
        let next = percent.unwrap_or(NONE);
        if SHOWN.swap(next, Ordering::SeqCst) != next {
            set_badge(percent);
        }
    }

    fn set_badge(percent: Option<u64>) {
        let Some(mtm) = objc2::MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        let label = percent.map(|p| format!("{p}%")).unwrap_or_default();
        let Ok(label) = std::ffi::CString::new(label) else {
            return;
        };
        // SAFETY: called on the AppKit main thread with a valid NSApplication
        unsafe {
            let tile: *mut AnyObject = msg_send![&*app, dockTile];
            if tile.is_null() {
                return;
            }
            let label: *mut AnyObject =
                msg_send![class!(NSString), stringWithUTF8String: label.as_ptr()];
            let _: () = msg_send![tile, setBadgeLabel: label];
            let _: () = msg_send![tile, display];
        }
    }
}

#[cfg(target_os = "windows")]
mod system {
    use std::mem::ManuallyDrop;

    use ::windows::Win32::Foundation::HWND;
    use ::windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use ::windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList, TBPF_NOPROGRESS};
    use gpui_kit::App;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use crate::shell::windows::on_main;

    thread_local! {
        // Never released: when the program ends, COM is gone before this would be
        static TASKBAR: ManuallyDrop<Option<ITaskbarList3>> = ManuallyDrop::new(connect());
    }

    fn connect() -> Option<ITaskbarList3> {
        // SAFETY: gpui sets up COM on the main thread, the only one that has windows
        let taskbar: ITaskbarList3 =
            unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER) }.ok()?;
        // SAFETY: the object was made right here
        unsafe { taskbar.HrInit() }.ok()?;
        Some(taskbar)
    }

    // Told again with every update, because a window that just opened has no button yet
    pub fn show(percent: Option<u64>, cx: &mut App) {
        on_main(cx, |window, _| {
            let Ok(handle) = HasWindowHandle::window_handle(window) else {
                return;
            };
            let RawWindowHandle::Win32(handle) = handle.as_raw() else {
                return;
            };
            let button = HWND(handle.hwnd.get() as *mut _);
            TASKBAR.with(|taskbar| {
                let Some(taskbar) = taskbar.as_ref() else {
                    return;
                };
                // SAFETY: the window is open as long as it is borrowed here
                let _ = unsafe {
                    match percent {
                        Some(percent) => taskbar.SetProgressValue(button, percent, 100),
                        None => taskbar.SetProgressState(button, TBPF_NOPROGRESS),
                    }
                };
            });
        });
    }
}

#[cfg(target_os = "linux")]
mod system {
    use gpui_kit::App;

    pub fn show(_: Option<u64>, _: &mut App) {}
}
