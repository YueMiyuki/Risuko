#[cfg(any(test, target_os = "linux", target_os = "android"))]
use std::collections::HashSet;
#[cfg(windows)]
use std::io;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RecoveryVolumeId {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    LinuxFsid {
        fs_type: u64,
        fsid: Vec<u8>,
        mount_root: Vec<u8>,
        mount_point: Vec<u8>,
    },
    #[cfg(any(target_os = "linux", target_os = "android"))]
    LinuxDev {
        dev: u64,
        mount_root: Vec<u8>,
        mount_point: Vec<u8>,
    },
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    Fsid(u64, Vec<u8>),
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    Dev(u64),
    #[cfg(windows)]
    WindowsGuid(String),
    #[cfg(all(not(unix), not(windows)))]
    Unknown,
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn encode_len_prefixed(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&bytes[..len as usize]);
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn decode_len_prefixed(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    if bytes.len() < 4 {
        return None;
    }
    let len = u32::from_le_bytes(bytes[..4].try_into().ok()?) as usize;
    let rest = &bytes[4..];
    if rest.len() < len {
        return None;
    }
    Some((&rest[..len], &rest[len..]))
}

pub(crate) fn recovery_volume_id(dir: &Path) -> Option<RecoveryVolumeId> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;

        let (mount_root, mount_point) = linux_mount_scope(dir)?;
        if let Ok(c_dir) = CString::new(dir.as_os_str().as_bytes()) {
            // SAFETY: libc::statfs is a plain C struct valid when zero-initialized
            let mut st: libc::statfs = unsafe { std::mem::zeroed() };
            // SAFETY: c_dir is NUL-terminated and st points to writable statfs storage
            if unsafe { libc::statfs(c_dir.as_ptr(), &mut st) } == 0 {
                // SAFETY: st.f_fsid is initialized POD storage from statfs
                let fsid = unsafe {
                    std::slice::from_raw_parts(
                        std::ptr::from_ref(&st.f_fsid).cast::<u8>(),
                        std::mem::size_of_val(&st.f_fsid),
                    )
                };
                if fsid.iter().any(|&b| b != 0) {
                    #[allow(clippy::unnecessary_cast)]
                    let fs_type = (st.f_type as u64) & 0xFFFF_FFFF;
                    return Some(RecoveryVolumeId::LinuxFsid {
                        fs_type,
                        fsid: fsid.to_vec(),
                        mount_root,
                        mount_point,
                    });
                }
            }
        }
        std::fs::metadata(dir)
            .ok()
            .map(|meta| RecoveryVolumeId::LinuxDev {
                dev: meta.dev(),
                mount_root,
                mount_point,
            })
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;

        if let Ok(c_dir) = CString::new(dir.as_os_str().as_bytes()) {
            // SAFETY: libc::statfs is a plain C struct valid when zero-initialized
            let mut st: libc::statfs = unsafe { std::mem::zeroed() };
            // SAFETY: c_dir is NUL-terminated and st points to writable statfs storage
            if unsafe { libc::statfs(c_dir.as_ptr(), &mut st) } == 0 {
                // SAFETY: st.f_fsid is initialized POD storage from statfs
                let fsid = unsafe {
                    std::slice::from_raw_parts(
                        std::ptr::from_ref(&st.f_fsid).cast::<u8>(),
                        std::mem::size_of_val(&st.f_fsid),
                    )
                };
                if fsid.iter().any(|&b| b != 0) {
                    #[allow(clippy::unnecessary_cast)]
                    let fs_type = (st.f_type as u64) & 0xFFFF_FFFF;
                    return Some(RecoveryVolumeId::Fsid(fs_type, fsid.to_vec()));
                }
            }
        }
        std::fs::metadata(dir)
            .ok()
            .map(|meta| RecoveryVolumeId::Dev(meta.dev()))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;

        let mount = windows_volume_mount_point(dir)?;
        let mount_w: Vec<u16> = mount.encode_utf16().chain(Some(0)).collect();
        let mut guid = vec![0u16; 64];
        loop {
            // SAFETY: mount_w is NUL-terminated and guid has capacity guid.len() u16 elements
            let ok = unsafe {
                GetVolumeNameForVolumeMountPointW(
                    mount_w.as_ptr(),
                    guid.as_mut_ptr(),
                    guid.len() as u32,
                )
            };
            if ok != 0 {
                let len = guid.iter().position(|&c| c == 0).unwrap_or(guid.len());
                if len == 0 {
                    return None;
                }
                return Some(RecoveryVolumeId::WindowsGuid(
                    String::from_utf16_lossy(&guid[..len]).to_ascii_lowercase(),
                ));
            }
            if !matches!(
                io::Error::last_os_error().raw_os_error(),
                Some(122 | 206 | 234)
            ) || guid.len() >= 1024
            {
                return None;
            }
            guid.resize(guid.len() * 2, 0);
        }
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        let _ = dir;
        Some(RecoveryVolumeId::Unknown)
    }
}

pub(crate) fn encode_recovery_volume_id(volume: Option<&RecoveryVolumeId>) -> Vec<u8> {
    let Some(volume) = volume else {
        return Vec::new();
    };
    #[cfg(any(target_os = "linux", target_os = "android"))]
    match volume {
        RecoveryVolumeId::LinuxFsid {
            fs_type,
            fsid,
            mount_root,
            mount_point,
        } => {
            let mut out =
                Vec::with_capacity(21 + fsid.len() + mount_root.len() + mount_point.len());
            out.push(13);
            out.extend_from_slice(&fs_type.to_le_bytes());
            encode_len_prefixed(&mut out, fsid);
            encode_len_prefixed(&mut out, mount_root);
            encode_len_prefixed(&mut out, mount_point);
            out
        }
        RecoveryVolumeId::LinuxDev {
            dev,
            mount_root,
            mount_point,
        } => {
            let mut out = Vec::with_capacity(17 + mount_root.len() + mount_point.len());
            out.push(14);
            out.extend_from_slice(&dev.to_le_bytes());
            encode_len_prefixed(&mut out, mount_root);
            encode_len_prefixed(&mut out, mount_point);
            out
        }
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    match volume {
        RecoveryVolumeId::Fsid(fs_type, fsid) => {
            let mut out = Vec::with_capacity(9 + fsid.len());
            out.push(10);
            out.extend_from_slice(&fs_type.to_le_bytes());
            out.extend_from_slice(fsid);
            out
        }
        RecoveryVolumeId::Dev(dev) => {
            let mut out = Vec::with_capacity(9);
            out.push(11);
            out.extend_from_slice(&dev.to_le_bytes());
            out
        }
    }
    #[cfg(windows)]
    match volume {
        RecoveryVolumeId::WindowsGuid(guid) => {
            let mut out = Vec::with_capacity(1 + guid.len());
            out.push(12);
            out.extend_from_slice(guid.as_bytes());
            out
        }
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        let _ = volume;
        vec![0]
    }
}

pub(crate) fn decode_recovery_volume_id(bytes: &[u8]) -> Option<RecoveryVolumeId> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        match bytes.first().copied()? {
            13 if bytes.len() > 9 => {
                let fs_type = u64::from_le_bytes(bytes[1..9].try_into().ok()?);
                let (fsid, rest) = decode_len_prefixed(&bytes[9..])?;
                let (mount_root, rest) = decode_len_prefixed(rest)?;
                let (mount_point, rest) = decode_len_prefixed(rest)?;
                if fsid.is_empty() || !rest.is_empty() {
                    return None;
                }
                Some(RecoveryVolumeId::LinuxFsid {
                    fs_type,
                    fsid: fsid.to_vec(),
                    mount_root: mount_root.to_vec(),
                    mount_point: mount_point.to_vec(),
                })
            }
            14 if bytes.len() > 9 => {
                let dev = u64::from_le_bytes(bytes[1..9].try_into().ok()?);
                let (mount_root, rest) = decode_len_prefixed(&bytes[9..])?;
                let (mount_point, rest) = decode_len_prefixed(rest)?;
                if !rest.is_empty() {
                    return None;
                }
                Some(RecoveryVolumeId::LinuxDev {
                    dev,
                    mount_root: mount_root.to_vec(),
                    mount_point: mount_point.to_vec(),
                })
            }
            _ => None,
        }
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    {
        match bytes.first().copied()? {
            10 if bytes.len() > 9 => {
                let fs_type = u64::from_le_bytes(bytes[1..9].try_into().ok()?);
                Some(RecoveryVolumeId::Fsid(fs_type, bytes[9..].to_vec()))
            }
            11 if bytes.len() == 9 => {
                let dev = u64::from_le_bytes(bytes[1..9].try_into().ok()?);
                Some(RecoveryVolumeId::Dev(dev))
            }
            _ => None,
        }
    }
    #[cfg(windows)]
    {
        if bytes.first() != Some(&12) || bytes.len() <= 1 {
            return None;
        }
        let text = std::str::from_utf8(&bytes[1..]).ok()?;
        Some(RecoveryVolumeId::WindowsGuid(text.to_string()))
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        (bytes == [0]).then_some(RecoveryVolumeId::Unknown)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct VolumeKey(
    #[cfg(any(target_os = "linux", target_os = "android"))] pub(crate) (u64, Option<u64>),
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))] pub(crate) u64,
    #[cfg(windows)] pub(crate) String,
    #[cfg(all(not(unix), not(windows)))] (),
);

#[cfg(any(test, target_os = "linux", target_os = "android"))]
fn unescape_mountinfo_bytes(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\\' && i + 3 < raw.len() {
            let d0 = raw[i + 1];
            let d1 = raw[i + 2];
            let d2 = raw[i + 3];
            if (b'0'..=b'7').contains(&d0)
                && (b'0'..=b'7').contains(&d1)
                && (b'0'..=b'7').contains(&d2)
            {
                let val = ((d0 - b'0') << 6) | ((d1 - b'0') << 3) | (d2 - b'0');
                out.push(val);
                i += 4;
                continue;
            }
        }
        out.push(raw[i]);
        i += 1;
    }
    out
}

#[cfg(any(test, target_os = "linux", target_os = "android"))]
fn path_bytes_has_prefix(path: &[u8], mount_point: &[u8]) -> bool {
    if mount_point.is_empty() {
        return false;
    }
    if mount_point == b"/" {
        return path.starts_with(b"/");
    }
    path == mount_point
        || (path.starts_with(mount_point)
            && (mount_point.ends_with(b"/") || path.get(mount_point.len()) == Some(&b'/')))
}

#[cfg(any(test, target_os = "linux", target_os = "android"))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct MountInfoEntry {
    mount_id: u64,
    parent_id: u64,
    mount_root: Vec<u8>,
    mount_point: Vec<u8>,
}

#[cfg(any(test, target_os = "linux", target_os = "android"))]
fn parse_mountinfo_entries(content: &[u8]) -> Vec<MountInfoEntry> {
    let mut entries = Vec::new();
    for line in content.split(|&b| b == b'\n') {
        let mut fields = line.split(|&b| b == b' ');
        let (Some(id_bytes), Some(parent_bytes)) = (fields.next(), fields.next()) else {
            continue;
        };
        let (Some(Ok(mount_id)), Some(Ok(parent_id))) = (
            std::str::from_utf8(id_bytes).ok().map(str::parse::<u64>),
            std::str::from_utf8(parent_bytes)
                .ok()
                .map(str::parse::<u64>),
        ) else {
            continue;
        };
        let (Some(_), Some(raw_mount_root), Some(raw_mount_point)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        entries.push(MountInfoEntry {
            mount_id,
            parent_id,
            mount_root: unescape_mountinfo_bytes(raw_mount_root),
            mount_point: unescape_mountinfo_bytes(raw_mount_point),
        });
    }
    entries
}

#[cfg(any(test, target_os = "linux", target_os = "android"))]
fn mount_info_from_mountinfo_bytes(
    content: &[u8],
    canonical_path: &[u8],
) -> Option<MountInfoEntry> {
    let entries = parse_mountinfo_entries(content);
    let ids: HashSet<u64> = entries.iter().map(|e| e.mount_id).collect();
    let mut current = entries
        .iter()
        .rev()
        .find(|e| {
            (e.parent_id == e.mount_id || !ids.contains(&e.parent_id))
                && path_bytes_has_prefix(canonical_path, &e.mount_point)
        })?
        .clone();
    let mut visited = HashSet::from([current.mount_id]);
    loop {
        let mut next: Option<&MountInfoEntry> = None;
        for candidate in &entries {
            if candidate.parent_id != current.mount_id
                || visited.contains(&candidate.mount_id)
                || candidate.mount_point.len() < current.mount_point.len()
                || !path_bytes_has_prefix(canonical_path, &candidate.mount_point)
            {
                continue;
            }
            if next.is_none_or(|best| candidate.mount_point.len() <= best.mount_point.len()) {
                next = Some(candidate);
            }
        }
        let Some(child) = next else {
            return Some(current);
        };
        visited.insert(child.mount_id);
        current = child.clone();
    }
}

#[cfg(any(test, target_os = "linux", target_os = "android"))]
fn mount_info_by_id(content: &[u8], wanted_id: u64) -> Option<MountInfoEntry> {
    parse_mountinfo_entries(content)
        .into_iter()
        .find(|entry| entry.mount_id == wanted_id)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn linux_statx_mount_id(dir: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_dir = CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: libc::statx is a plain C struct valid when zero-initialized
    let mut stx: libc::statx = unsafe { std::mem::zeroed() };
    // SAFETY: c_dir is NUL-terminated and stx points to writable statx storage
    let rc = unsafe {
        libc::syscall(
            libc::SYS_statx,
            libc::AT_FDCWD,
            c_dir.as_ptr(),
            0 as libc::c_int,
            libc::STATX_MNT_ID,
            std::ptr::from_mut(&mut stx),
        )
    };
    if rc == 0 && (stx.stx_mask & libc::STATX_MNT_ID) != 0 {
        Some(stx.stx_mnt_id)
    } else {
        None
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn linux_mount_id(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;

    if let Some(id) = linux_statx_mount_id(dir) {
        return Some(id);
    }
    let canonical = std::fs::canonicalize(dir).ok()?;
    let content = std::fs::read("/proc/self/mountinfo").ok()?;
    mount_info_from_mountinfo_bytes(&content, canonical.as_os_str().as_bytes())
        .map(|entry| entry.mount_id)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn linux_mount_scope(dir: &Path) -> Option<(Vec<u8>, Vec<u8>)> {
    use std::os::unix::ffi::OsStrExt;

    let content = std::fs::read("/proc/self/mountinfo").ok()?;
    if let Some(id) = linux_statx_mount_id(dir) {
        if let Some(entry) = mount_info_by_id(&content, id) {
            return Some((entry.mount_root, entry.mount_point));
        }
    }
    let canonical = std::fs::canonicalize(dir).ok()?;
    let entry = mount_info_from_mountinfo_bytes(&content, canonical.as_os_str().as_bytes())?;
    Some((entry.mount_root, entry.mount_point))
}

#[cfg(windows)]
fn windows_volume_mount_point(dir: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;

    let resolved = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let wide: Vec<u16> = resolved.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buf = vec![0u16; wide.len().saturating_add(2).max(260)];
    loop {
        // SAFETY: wide is NUL-terminated and buf has capacity buf.len() u16 elements
        let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        if ok != 0 {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            return Some(String::from_utf16_lossy(&buf[..len]));
        }
        if !matches!(
            io::Error::last_os_error().raw_os_error(),
            Some(122 | 206 | 234)
        ) || buf.len() >= 32768
        {
            return None;
        }
        buf.resize(buf.len() * 2, 0);
    }
}

pub(crate) fn volume_key(dir: &Path) -> Option<VolumeKey> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(dir).ok()?;
        Some(VolumeKey((meta.dev(), linux_mount_id(dir))))
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(dir)
            .ok()
            .map(|meta| VolumeKey(meta.dev()))
    }
    #[cfg(windows)]
    {
        windows_volume_mount_point(dir).map(|mount| VolumeKey(mount.to_ascii_lowercase()))
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        let _ = dir;
        Some(VolumeKey(()))
    }
}

#[cfg(test)]
mod tests;
