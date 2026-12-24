use std::fs::File;
use std::io;
use std::path::Path;

#[cfg(windows)]
pub fn mark_sparse(file: &File) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::{Ioctl::FSCTL_SET_SPARSE, IO::DeviceIoControl};
    let mut returned = 0u32;
    // SAFETY: the handle is valid for the call and the null buffers match the zero sizes passed
    unsafe {
        DeviceIoControl(
            file.as_raw_handle() as _,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        );
    }
}

#[cfg(not(windows))]
pub fn mark_sparse(_file: &File) {}

pub fn sync_path(path: &Path) -> io::Result<()> {
    // Windows only flushes a handle opened for writing, which a read-only file refuses
    match File::options().write(true).open(path) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let file = File::open(path)?;
            if cfg!(windows) {
                return Ok(());
            }
            sync_data(&file)
        }
        file => sync_data(&file?),
    }
}

pub fn sync_data(file: &File) -> io::Result<()> {
    or_next_best(file, file.sync_data())
}

pub fn sync_all(file: &File) -> io::Result<()> {
    or_next_best(file, file.sync_all())
}

// Some macOS shares refuse F_FULLFSYNC, which is what std uses, and some drives cannot flush at all
fn or_next_best(file: &File, full: io::Result<()>) -> io::Result<()> {
    match full {
        Err(e) if refused_full_sync(&e) => match plain_fsync(file) {
            Err(e) if !cannot_flush(&e) => Err(e),
            _ => Ok(()),
        },
        other => other,
    }
}

fn refused_full_sync(error: &io::Error) -> bool {
    #[cfg(target_vendor = "apple")]
    if matches!(error.raw_os_error(), Some(libc::ENOTTY | libc::EINVAL)) {
        return true;
    }
    cannot_flush(error)
}

fn cannot_flush(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED};
        let code = error.raw_os_error().map(|code| code as u32);
        if matches!(code, Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED)) {
            return true;
        }
    }
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ENOTTY) {
        return true;
    }
    error.kind() == io::ErrorKind::Unsupported
}

#[cfg(target_vendor = "apple")]
fn plain_fsync(file: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    loop {
        // SAFETY: the descriptor stays open while `file` is borrowed
        if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(not(target_vendor = "apple"))]
fn plain_fsync(_file: &File) -> io::Result<()> {
    Ok(())
}

pub fn pwrite_all(file: &File, mut offset: u64, mut buf: &[u8]) -> io::Result<()> {
    while !buf.is_empty() {
        #[cfg(unix)]
        let r = std::os::unix::fs::FileExt::write_at(file, buf, offset);
        #[cfg(windows)]
        let r = std::os::windows::fs::FileExt::seek_write(file, buf, offset);
        let n = match r {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "pwrite returned 0",
            ));
        }
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}

pub fn pread_exact(file: &File, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
    while !buf.is_empty() {
        #[cfg(unix)]
        let r = std::os::unix::fs::FileExt::read_at(file, buf, offset);
        #[cfg(windows)]
        let r = std::os::windows::fs::FileExt::seek_read(file, buf, offset);
        let n = match r {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "pread at EOF"));
        }
        buf = &mut buf[n..];
        offset += n as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn only_a_refused_flush_falls_back() {
        let path = std::env::temp_dir().join(format!("risuko-sync-{}", std::process::id()));
        let mut file = File::create(&path).unwrap();
        file.write_all(b"data").unwrap();
        sync_path(&path).unwrap();
        let writable = std::fs::metadata(&path).unwrap().permissions();
        let mut read_only = writable.clone();
        read_only.set_readonly(true);
        std::fs::set_permissions(&path, read_only).unwrap();
        sync_path(&path).unwrap();
        std::fs::set_permissions(&path, writable).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(sync_path(&path).is_err());

        let failed = |kind: io::ErrorKind| or_next_best(&file, Err(kind.into()));
        assert!(failed(io::ErrorKind::Unsupported).is_ok());
        for kind in [io::ErrorKind::StorageFull, io::ErrorKind::PermissionDenied] {
            assert_eq!(failed(kind).unwrap_err().kind(), kind);
        }
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn a_refused_full_sync_runs_a_plain_fsync() {
        let socket = std::os::unix::net::UnixStream::pair().unwrap().0;
        let socket = File::from(std::os::fd::OwnedFd::from(socket));
        for code in [libc::ENOTSUP, libc::ENOTTY, libc::EINVAL] {
            let refused = Err(io::Error::from_raw_os_error(code));
            let error = or_next_best(&socket, refused).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(libc::EINVAL));
        }

        let path = std::env::temp_dir().join(format!("risuko-fullfsync-{}", std::process::id()));
        let file = File::create(&path).unwrap();
        for code in [libc::ENOTSUP, libc::ENOTTY, libc::EINVAL] {
            let refused = Err(io::Error::from_raw_os_error(code));
            assert!(or_next_best(&file, refused).is_ok());
        }
        drop(file);
        std::fs::remove_file(&path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cannot_flush_treats_enotty_as_unsupported_but_not_einval() {
        assert!(cannot_flush(&io::Error::from_raw_os_error(libc::ENOTTY)));
        assert!(!cannot_flush(&io::Error::from_raw_os_error(libc::EINVAL)));
    }
}
