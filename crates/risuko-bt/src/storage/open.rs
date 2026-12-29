use std::collections::HashSet;
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use risuko_util::sync::Mutex;

// The last component of a path from a torrent is never followed when it is a link
pub(super) fn options() -> OpenOptions {
    #[cfg_attr(not(unix), expect(unused_mut, reason = "only unix adds a flag"))]
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts
}

fn link_error(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("refusing to follow symlink at {}", path.display()),
    )
}

pub(super) fn verify_no_symlink_components(root: &Path, target: &Path) -> io::Result<()> {
    let is_link = |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink());
    if is_link(root) {
        return Err(link_error(root));
    }
    let Ok(below_root) = target.strip_prefix(root) else {
        return match is_link(target) {
            true => Err(link_error(target)),
            false => Ok(()),
        };
    };
    let mut current = root.to_path_buf();
    for component in below_root.components() {
        current.push(component);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.is_symlink() => return Err(link_error(&current)),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct PlainDirs(HashSet<PathBuf>);

impl PlainDirs {
    // A link does not count, so the full check runs and file preparation refuses it
    pub(crate) fn lead_to(&mut self, path: &Path, root: &Path) -> bool {
        path.ancestors()
            .skip(1)
            .take_while(|dir| dir.starts_with(root))
            .all(|dir| {
                self.0.contains(dir)
                    || (std::fs::symlink_metadata(dir).is_ok_and(|m| !m.is_symlink())
                        && self.0.insert(dir.to_path_buf()))
            })
    }
}

pub(super) fn plain_file(
    path: &Path,
    root: &Path,
    dirs: &mut PlainDirs,
) -> io::Result<Option<Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && dirs.lead_to(path, root) => Ok(Some(meta)),
        Ok(_) => Err(io::ErrorKind::InvalidInput.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

// Which files a torrent may touch, and the ones it has created or opened so far
#[derive(Clone)]
pub(super) struct Ownership {
    pub(super) allow_existing: bool,
    pub(super) files: Arc<Mutex<Vec<bool>>>,
}

impl Ownership {
    pub(super) fn may_open(&self, idx: usize) -> bool {
        self.allow_existing || self.files.lock().get(idx).copied().unwrap_or(false)
    }

    pub(super) fn claim(&self, idx: usize) {
        if let Some(owned) = self.files.lock().get_mut(idx) {
            *owned = true;
        }
    }

    pub(super) fn open_for_reading(
        &self,
        root: &Path,
        path: &Path,
        idx: usize,
    ) -> io::Result<File> {
        verify_no_symlink_components(root, path)?;
        if !self.may_open(idx) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("refusing to read unowned file at {}", path.display()),
            ));
        }
        options().read(true).open(path)
    }

    pub(super) fn open_for_writing(
        &self,
        root: &Path,
        path: &Path,
        idx: usize,
    ) -> io::Result<File> {
        verify_no_symlink_components(root, path)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            verify_no_symlink_components(root, parent)?;
        }
        let mut opts = options();
        opts.read(true).write(true);
        if self.may_open(idx) {
            opts.create(true).truncate(false);
        } else {
            opts.create_new(true);
        }
        let file = opts.open(path)?;
        self.claim(idx);
        Ok(file)
    }
}

#[cfg(unix)]
pub(super) fn executable_bits(mode: u32) -> u32 {
    0o100 | ((mode & 0o040) >> 2) | ((mode & 0o004) >> 2)
}

#[cfg(unix)]
pub(super) fn set_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let file = options().read(true).open(path)?;
    let meta = file.metadata()?;
    let mode = meta.permissions().mode() & 0o7777;
    if !meta.is_file() || mode & 0o111 != 0 {
        return Ok(());
    }
    file.set_permissions(std::fs::Permissions::from_mode(
        mode | executable_bits(mode),
    ))
}

#[cfg(not(unix))]
pub(super) fn set_executable(_path: &Path) -> io::Result<()> {
    Ok(())
}
