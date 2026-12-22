use std::fs::File;
use std::io;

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

pub fn sync_data(file: &File) -> io::Result<()> {
    or_plain_fsync(file, file.sync_data())
}

pub fn sync_all(file: &File) -> io::Result<()> {
    or_plain_fsync(file, file.sync_all())
}

// Some macOS SMB shares refuse F_FULLFSYNC, which is what std uses
#[cfg(target_vendor = "apple")]
fn or_plain_fsync(file: &File, full: io::Result<()>) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    match full {
        Err(e) if e.raw_os_error() == Some(libc::ENOTSUP) => loop {
            // SAFETY: the descriptor stays open while `file` is borrowed
            if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        },
        other => other,
    }
}

#[cfg(not(target_vendor = "apple"))]
fn or_plain_fsync(_file: &File, full: io::Result<()>) -> io::Result<()> {
    full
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

#[cfg(all(test, target_vendor = "apple"))]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn only_a_refused_full_sync_falls_back_to_fsync() {
        let path = std::env::temp_dir().join(format!("risuko-sync-{}", std::process::id()));
        let mut file = File::create(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        file.write_all(b"data").unwrap();
        let failed = |code| or_plain_fsync(&file, Err(io::Error::from_raw_os_error(code)));

        assert!(failed(libc::ENOTSUP).is_ok());
        for code in [libc::EIO, libc::ENOSPC, libc::EBADF] {
            assert_eq!(failed(code).unwrap_err().raw_os_error(), Some(code));
        }

        // fsync is refused on a socket, so its own error must come back
        let socket = std::os::unix::net::UnixStream::pair().unwrap().0;
        let socket = File::from(std::os::fd::OwnedFd::from(socket));
        let refused = Err(io::Error::from_raw_os_error(libc::ENOTSUP));
        assert!(or_plain_fsync(&socket, refused).is_err());
    }
}
