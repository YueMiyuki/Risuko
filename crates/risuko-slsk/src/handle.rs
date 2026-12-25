use std::fs::{File, OpenOptions};
use std::path::Path;

#[cfg(unix)]
pub(crate) fn open_exact(expected: &Path) -> Option<(File, u64)> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::{AsRawFd, FromRawFd};

    let parent = expected.parent()?;
    let name = expected.file_name()?;
    let mut dir_opts = OpenOptions::new();
    dir_opts
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW);
    let dir = dir_opts.open(parent).ok()?;
    if !opened_at(&dir, parent) {
        return None;
    }
    let c_name = CString::new(name.as_bytes()).ok()?;
    // SAFETY: `dir` is an open directory fd and `c_name` is a valid NUL-terminated path component
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return None;
    }
    // SAFETY: `fd` was returned by `openat` and ownership transfers exclusively to `File`
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    // SAFETY: clearing O_NONBLOCK on a valid regular-file descriptor
    unsafe {
        let flags = libc::fcntl(file.as_raw_fd(), libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(file.as_raw_fd(), libc::F_SETFL, flags & !libc::O_NONBLOCK);
        }
    }
    Some((file, meta.len()))
}

#[cfg(windows)]
pub(crate) fn open_exact(expected: &Path) -> Option<(File, u64)> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };

    let parent = expected.parent()?;
    let mut dir_opts = OpenOptions::new();
    dir_opts
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    let dir = dir_opts.open(parent).ok()?;
    let dir_meta = dir.metadata().ok()?;
    if !dir_meta.is_dir()
        || (dir_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || !opened_at(&dir, parent)
    {
        return None;
    }

    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let file = options.open(expected).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return None;
    }
    if opened_at(&file, expected) {
        return Some((file, meta.len()));
    }
    // Hard-linked files may resolve to a sibling link name via GetFinalPathNameByHandleW
    if !opened_at(&dir, parent) {
        return None;
    }
    let check = options.open(expected).ok()?;
    let check_meta = check.metadata().ok()?;
    if !check_meta.is_file() || (check_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return None;
    }
    (same_file_id(&file, &check) && opened_at(&dir, parent)).then_some((file, meta.len()))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn open_exact(expected: &Path) -> Option<(File, u64)> {
    let file = OpenOptions::new().read(true).open(expected).ok()?;
    let meta = file.metadata().ok()?;
    (meta.is_file() && expected.canonicalize().ok().as_deref() == Some(expected))
        .then_some((file, meta.len()))
}

#[cfg(windows)]
fn same_file_id(a: &File, b: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };

    let info = |file: &File| -> Option<(u32, u32, u32)> {
        let mut out = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
        // SAFETY: `file` is open and `out` is a valid writable BY_HANDLE_FILE_INFORMATION buffer
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), out.as_mut_ptr()) };
        if ok == 0 {
            return None;
        }
        // SAFETY: `GetFileInformationByHandle` succeeded and initialized `out`
        let info = unsafe { out.assume_init() };
        Some((
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
        ))
    };
    matches!((info(a), info(b)), (Some(x), Some(y)) if x == y)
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
