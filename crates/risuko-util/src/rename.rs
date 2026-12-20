use std::io;
use std::path::Path;

pub fn is_existing_entry_error(err: &io::Error, path: &Path) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::AlreadyExists | io::ErrorKind::IsADirectory
    ) || (err.kind() == io::ErrorKind::PermissionDenied && std::fs::symlink_metadata(path).is_ok())
}

pub enum NoReplace {
    Renamed,
    Exists,
    Unsupported,
}

pub fn rename_noreplace(src: &Path, dst: &Path) -> io::Result<NoReplace> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        const RENAME_EXCL: libc::c_uint = 0x0000_0004;
        extern "C" {
            fn renamex_np(
                from: *const libc::c_char,
                to: *const libc::c_char,
                flags: libc::c_uint,
            ) -> libc::c_int;
        }

        let src_c = CString::new(src.as_os_str().as_bytes()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "interior NUL in source path")
        })?;
        let dst_c = CString::new(dst.as_os_str().as_bytes()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "interior NUL in target path")
        })?;
        // SAFETY: both CStrings are valid NUL-terminated paths for the duration of the call
        let rc = unsafe { renamex_np(src_c.as_ptr(), dst_c.as_ptr(), RENAME_EXCL) };
        if rc == 0 {
            return Ok(NoReplace::Renamed);
        }
        let err = io::Error::last_os_error();
        if is_existing_entry_error(&err, dst) {
            return Ok(NoReplace::Exists);
        }
        if err.raw_os_error().is_some_and(|code| {
            code == libc::ENOTSUP
                || code == libc::EOPNOTSUPP
                || code == libc::ENOSYS
                || code == libc::EINVAL
        }) {
            return Ok(NoReplace::Unsupported);
        }
        Err(err)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        const RENAME_NOREPLACE: libc::c_uint = 1;

        let src_c = CString::new(src.as_os_str().as_bytes()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "interior NUL in source path")
        })?;
        let dst_c = CString::new(dst.as_os_str().as_bytes()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "interior NUL in target path")
        })?;
        // SAFETY: both CStrings are valid NUL-terminated paths for the duration of the syscall
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                src_c.as_ptr(),
                libc::AT_FDCWD,
                dst_c.as_ptr(),
                RENAME_NOREPLACE,
            )
        };
        if rc == 0 {
            return Ok(NoReplace::Renamed);
        }
        let err = io::Error::last_os_error();
        if is_existing_entry_error(&err, dst) {
            return Ok(NoReplace::Exists);
        }
        if err.raw_os_error().is_some_and(|code| {
            code == libc::EINVAL
                || code == libc::ENOSYS
                || code == libc::ENOTSUP
                || code == libc::EOPNOTSUPP
        }) {
            return Ok(NoReplace::Unsupported);
        }
        Err(err)
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

        let src_w: Vec<u16> = src.as_os_str().encode_wide().chain(Some(0)).collect();
        let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: both UTF-16 slices are NUL-terminated for the duration of MoveFileExW
        let ok = unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), 0) };
        if ok != 0 {
            return Ok(NoReplace::Renamed);
        }
        let err = io::Error::last_os_error();
        if is_existing_entry_error(&err, dst) {
            return Ok(NoReplace::Exists);
        }
        Err(err)
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "linux",
        target_os = "android",
        target_os = "windows"
    )))]
    {
        let _ = (src, dst);
        Ok(NoReplace::Unsupported)
    }
}

#[cfg(test)]
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_name_that_is_taken_is_not_renamed_over() {
        let dir = std::env::temp_dir().join(format!("risuko-noreplace-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (from, to) = (dir.join("from"), dir.join("to"));

        fs::write(&from, b"first").unwrap();
        let renamed = rename_noreplace(&from, &to).unwrap();
        assert!(matches!(renamed, NoReplace::Renamed));
        assert_eq!(fs::read(&to).unwrap(), b"first");
        assert!(!from.exists());

        fs::write(&from, b"second").unwrap();
        let refused = rename_noreplace(&from, &to).unwrap();
        assert!(matches!(refused, NoReplace::Exists));
        assert_eq!(fs::read(&to).unwrap(), b"first");
        assert_eq!(fs::read(&from).unwrap(), b"second");
        let _ = fs::remove_dir_all(&dir);
    }
}
