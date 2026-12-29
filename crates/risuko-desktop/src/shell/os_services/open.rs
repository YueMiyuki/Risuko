#[cfg(target_os = "windows")]
use std::ffi::OsStr;
use std::path::Path;
#[cfg(target_os = "windows")]
use std::path::PathBuf;

#[cfg(target_os = "windows")]
pub(super) fn wide(text: &OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    text.encode_wide().chain(std::iter::once(0)).collect()
}

fn validate_external_url(url: &str) -> Result<risuko_http::Url, String> {
    let parsed = risuko_http::Url::parse(url.trim()).map_err(|e| e.to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("Unsupported URL scheme: {}", parsed.scheme()));
    }
    Ok(parsed)
}

pub fn open_url(url: &str) -> Result<(), String> {
    let parsed = validate_external_url(url)?;
    launch(parsed.as_str().as_ref())
}

pub fn open_url_detached(url: &'static str) {
    let _ = std::thread::Builder::new()
        .name("risuko-open".into())
        .spawn(move || {
            let _ = open_url(url);
        });
}

pub fn open_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("Path must be absolute".to_string());
    }
    #[cfg(target_os = "windows")]
    let path = &shell_path(path);
    launch(path.as_os_str())
}

// ShellExecute can run `name.exe` for a folder `name` given without a trailing separator
#[cfg(target_os = "windows")]
fn shell_path(path: &Path) -> PathBuf {
    let path: PathBuf = path.components().collect();
    if path.is_dir() {
        path.join("")
    } else {
        path
    }
}

#[cfg(not(target_os = "windows"))]
fn launch(target: &std::ffi::OsStr) -> Result<(), String> {
    open::that_detached(target).map_err(|e| e.to_string())
}

// open::that_detached starts PowerShell, and its ShellExecute feature treats folders differently
#[cfg(target_os = "windows")]
fn launch(target: &std::ffi::OsStr) -> Result<(), String> {
    use windows_sys::Win32::Foundation::ERROR_CANCELLED;
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let _com = ComApartment::enter();
    let wide = wide(target);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpFile: wide.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..SHELLEXECUTEINFOW::default()
    };
    // SAFETY: info is initialised and lpFile is NUL-terminated UTF-16 that outlives the call
    if unsafe { ShellExecuteExW(&mut info) } != 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    // the user dismissed the elevation or security prompt
    if err.raw_os_error() == Some(ERROR_CANCELLED as i32) {
        return Ok(());
    }
    Err(err.to_string())
}

#[cfg(target_os = "windows")]
struct ComApartment(bool);

#[cfg(target_os = "windows")]
impl ComApartment {
    fn enter() -> Self {
        use windows_sys::Win32::System::Com::{
            CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
        };
        let flags = (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32;
        // SAFETY: the reserved pointer is null; a successful call is balanced in drop
        Self(unsafe { CoInitializeEx(std::ptr::null(), flags) } >= 0)
    }
}

#[cfg(target_os = "windows")]
impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx on this thread
            unsafe { windows_sys::Win32::System::Com::CoUninitialize() }
        }
    }
}

pub fn reveal_in_folder(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("Path must be absolute".to_string());
    }
    #[cfg(target_os = "macos")]
    {
        let is_app = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("app"));
        let mut open = std::process::Command::new("open");
        if !path.is_dir() || is_app {
            open.arg("-R");
        }
        match open.arg("--").arg(path).status() {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(format!("open exited with {status}")),
            Err(err) => Err(err.to_string()),
        }
    }
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::Shell::{
            ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems,
        };
        let wide = wide(path.as_os_str());
        let _com = ComApartment::enter();
        // SAFETY: wide is NUL-terminated UTF-16 and pidl is freed via ILFree when non-null
        let hr = unsafe {
            let pidl = ILCreateFromPathW(wide.as_ptr());
            if pidl.is_null() {
                -1
            } else {
                let res = SHOpenFolderAndSelectItems(pidl, 0, std::ptr::null(), 0);
                ILFree(pidl);
                res
            }
        };
        if hr >= 0 {
            Ok(())
        } else {
            open_path(path.parent().unwrap_or(path))
        }
    }
    #[cfg(target_os = "linux")]
    {
        let target = if path.is_dir() {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        open_path(target)
    }
}

#[cfg(test)]
mod tests {
    use super::validate_external_url;

    #[cfg(target_os = "windows")]
    #[test]
    fn folders_are_launched_with_a_trailing_separator() {
        let dir = std::env::temp_dir();
        let forward = dir.to_string_lossy().replace('\\', "/");
        let launched = super::shell_path(std::path::Path::new(forward.trim_end_matches('/')));
        let launched = launched.to_string_lossy();
        assert!(launched.ends_with('\\') && !launched.contains('/'));
    }

    #[test]
    fn validate_external_url_allows_only_http_and_https() {
        assert!(validate_external_url("https://risuko.app/docs").is_ok());
        assert!(validate_external_url("http://example.com").is_ok());
        assert!(validate_external_url("file:///etc/passwd").is_err());
        assert!(validate_external_url("javascript:alert(1)").is_err());
        assert!(validate_external_url("not a url").is_err());
    }
}
