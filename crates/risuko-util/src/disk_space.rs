use std::io;
use std::path::Path;

#[cfg(unix)]
fn to_u64<T: TryInto<u64>>(value: T) -> u64 {
    value.try_into().unwrap_or(0)
}

#[cfg(unix)]
fn statvfs_path(path: &Path) -> io::Result<libc::statvfs> {
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;

    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;
    let mut stat = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: cpath is a valid NUL-terminated path and stat points to writable storage
    if unsafe { libc::statvfs(cpath.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statvfs succeeded and initialized stat
    Ok(unsafe { stat.assume_init() })
}

#[cfg(windows)]
fn query_windows_space(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let call = |target: &Path| -> io::Result<(u64, u64)> {
        let wide: Vec<u16> = target
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut avail = 0u64;
        let mut total = 0u64;
        let mut free = 0u64;
        // SAFETY: wide is NUL-terminated UTF-16 and output pointers are valid writable u64s
        let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((avail, total))
    };

    match call(path) {
        Ok(res) => Ok(res),
        Err(err) => {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                if path.is_file() {
                    return call(parent);
                }
            }
            Err(err)
        }
    }
}

pub fn available_space(path: &Path) -> io::Result<u64> {
    #[cfg(unix)]
    {
        let s = statvfs_path(path)?;
        let unit = if s.f_frsize > 0 {
            to_u64(s.f_frsize)
        } else {
            to_u64(s.f_bsize)
        };
        Ok(to_u64(s.f_bavail).saturating_mul(unit))
    }
    #[cfg(windows)]
    {
        query_windows_space(path).map(|(avail, _)| avail)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "disk space query unsupported on this platform",
        ))
    }
}

pub fn total_space(path: &Path) -> io::Result<u64> {
    #[cfg(unix)]
    {
        let s = statvfs_path(path)?;
        let unit = if s.f_frsize > 0 {
            to_u64(s.f_frsize)
        } else {
            to_u64(s.f_bsize)
        };
        Ok(to_u64(s.f_blocks).saturating_mul(unit))
    }
    #[cfg(windows)]
    {
        query_windows_space(path).map(|(_, total)| total)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "disk space query unsupported on this platform",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_nonzero_space_for_temp_dir() {
        let dir = std::env::temp_dir();
        let avail = available_space(&dir).unwrap();
        let total = total_space(&dir).unwrap();
        assert!(total > 0);
        assert!(avail <= total);
    }
}
