use std::fs::{File, OpenOptions};
use std::path::Path;

pub(crate) fn open_exact(expected: &Path) -> Option<(File, u64)> {
    let mut options = OpenOptions::new();
    options.read(true);
    // Opening a pipe that took the file's place must not block
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(expected).ok()?;
    let meta = file.metadata().ok()?;
    (meta.is_file() && opened_at(&file, expected)).then_some((file, meta.len()))
}

// The path is read back from the open handle, so swapping links afterwards changes nothing
#[cfg(windows)]
fn opened_at(file: &File, expected: &Path) -> bool {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;

    let mut buf = vec![0u16; 1024];
    loop {
        // SAFETY: the handle is open for the lifetime of `file` and the length is that of `buf`
        let len = unsafe {
            GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, 0)
        } as usize;
        if len == 0 {
            return false;
        }
        if len < buf.len() {
            return Path::new(&std::ffi::OsString::from_wide(&buf[..len])) == expected;
        }
        buf.resize(len + 1, 0);
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn opened_at(file: &File, expected: &Path) -> bool {
    use std::os::fd::AsRawFd;
    std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
        .is_ok_and(|path| path == expected)
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn opened_at(file: &File, expected: &Path) -> bool {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH writes at most PATH_MAX bytes, the size of `buf`
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } == -1 {
        return false;
    }
    let len = buf.iter().position(|byte| *byte == 0).unwrap_or(buf.len());
    Path::new(std::ffi::OsStr::from_bytes(&buf[..len])) == expected
}

#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios"
    ))
))]
fn opened_at(file: &File, expected: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Ok(open), Ok(named), Ok(canonical)) = (
        file.metadata(),
        std::fs::symlink_metadata(expected),
        expected.canonicalize(),
    ) else {
        return false;
    };
    canonical == expected && open.dev() == named.dev() && open.ino() == named.ino()
}
