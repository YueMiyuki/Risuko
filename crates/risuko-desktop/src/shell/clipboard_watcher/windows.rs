use std::cell::OnceCell;
use std::ptr;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, GetClipboardData, OpenClipboard,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW, HWND_MESSAGE,
    MSG, WM_CLIPBOARDUPDATE, WNDCLASSW,
};

use super::Offers;

const CF_UNICODETEXT: u32 = 13;

pub struct Running;

thread_local! {
    // The window procedure runs on the thread that made the window
    static OFFERS: OnceCell<Offers> = const { OnceCell::new() };
}

struct OpenedClipboard;

impl OpenedClipboard {
    fn open() -> Option<Self> {
        for attempt in 0..5 {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            // SAFETY: a null window opens the clipboard for the current task
            if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
                return Some(Self);
            }
        }
        None
    }
}

impl Drop for OpenedClipboard {
    fn drop(&mut self) {
        // SAFETY: the clipboard was opened by open()
        unsafe {
            CloseClipboard();
        }
    }
}

fn read_text() -> Option<String> {
    let _open = OpenedClipboard::open()?;
    // SAFETY: the clipboard is open, the handle stays valid until it is closed
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
    if handle.is_null() {
        return None;
    }
    // SAFETY: the handle is a global memory block
    let (size, locked) = unsafe { (GlobalSize(handle), GlobalLock(handle)) };
    if locked.is_null() {
        return None;
    }
    let most = (size / 2).min(64 * 1024);
    // SAFETY: the block holds at least `most` UTF-16 units while locked
    let units = unsafe { std::slice::from_raw_parts(locked.cast::<u16>(), most) };
    let length = units.iter().position(|unit| *unit == 0).unwrap_or(most);
    let text = String::from_utf16_lossy(&units[..length]);
    // SAFETY: the handle was locked above
    unsafe {
        GlobalUnlock(handle);
    }
    Some(text)
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message != WM_CLIPBOARDUPDATE {
        // SAFETY: forwards what is not handled here to the default procedure
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    OFFERS.with(|offers| {
        let wanted = offers.get().filter(|o| o.core.clipboard_watch_enabled());
        if let (Some(offers), Some(text)) = (wanted, wanted.and_then(|_| read_text())) {
            offers.offer(&text);
        }
    });
    0
}

fn watch(offers: Offers) {
    OFFERS.with(|slot| {
        let _ = slot.set(offers);
    });
    let name: Vec<u16> = "RisukoClipboardWatch\0".encode_utf16().collect();
    // SAFETY: a message-only window and its message loop on this thread
    unsafe {
        let instance = GetModuleHandleW(ptr::null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: name.as_ptr(),
            ..WNDCLASSW::default()
        };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            0,
            name.as_ptr(),
            name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            ptr::null_mut(),
            instance,
            ptr::null(),
        );
        if window.is_null() || AddClipboardFormatListener(window) == 0 {
            tracing::warn!("Clipboard watch unavailable");
            return;
        }
        let mut message = MSG::default();
        while GetMessageW(&mut message, ptr::null_mut(), 0, 0) > 0 {
            DispatchMessageW(&message);
        }
    }
}

pub fn start(offers: Offers) -> Running {
    let spawned = std::thread::Builder::new()
        .name("risuko-clipboard-watch".into())
        .spawn(move || watch(offers));
    if let Err(err) = spawned {
        tracing::warn!("Clipboard watch unavailable: {err}");
    }
    Running
}
