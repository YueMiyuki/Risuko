use std::fs::File;

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd"
))]
pub(super) fn is_hole(file: &File, offset: u64, len: usize) -> bool {
    use std::io;
    use std::os::fd::AsRawFd;
    // Plain lseek truncates offsets past 2 GiB on 32-bit Linux and Android
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    use libc::{lseek, off_t};
    #[cfg(any(target_os = "linux", target_os = "android"))]
    use libc::{lseek64 as lseek, off64_t as off_t};

    let Ok(start) = off_t::try_from(offset) else {
        return false;
    };
    // SAFETY: the descriptor stays open while `file` is borrowed and all other I/O is positional
    let seek = |whence| unsafe { lseek(file.as_raw_fd(), start, whence) };
    let hole = match u64::try_from(seek(libc::SEEK_DATA)) {
        Ok(data) => data >= offset + len as u64,
        Err(_) => io::Error::last_os_error().raw_os_error() == Some(libc::ENXIO),
    };
    // Inside a stretch of data, some macOS versions answer SEEK_DATA with the start of the next one
    hole && seek(libc::SEEK_HOLE) == start && !hides_its_data(file)
}

// macOS reports a compressed or evicted file as a hole though reading it returns data
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn hides_its_data(file: &File) -> bool {
    use std::os::fd::AsRawFd;
    const SF_DATALESS: u32 = 0x4000_0000;
    // SAFETY: an all zero stat is a valid value to overwrite
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: the descriptor stays open while `file` is borrowed
    let read = unsafe { libc::fstat(file.as_raw_fd(), &mut stat) } == 0;
    !read || stat.st_flags & (libc::UF_COMPRESSED | SF_DATALESS) != 0
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
fn hides_its_data(_file: &File) -> bool {
    false
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd"
)))]
pub(super) fn is_hole(_file: &File, _offset: u64, _len: usize) -> bool {
    false
}
