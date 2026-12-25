use crate::{
    staging::{
        has_staging_owner_file, is_existing_entry_error, StagingDir, ACTIVE_STAGING_DIRS,
        STAGING_PREFIX,
    },
    util::CancelSignal,
};
use anyhow::{Context as _, Result};
use iroh_blobs::{
    api::{
        blobs::{Blobs, ExportMode, ExportOptions},
        Store,
    },
    Hash,
};
use std::{
    collections::{HashMap, HashSet},
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
};

const FLUSH_JOBS: usize = 32;

fn validate_publish_target(target: &Path) -> io::Result<()> {
    let Some(mut cur) = target.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(());
    };
    let existing = loop {
        if std::fs::symlink_metadata(cur).is_ok() {
            break Some(cur);
        }
        let Some(parent) = cur.parent() else {
            break None;
        };
        if parent.as_os_str().is_empty() {
            break None;
        }
        cur = parent;
    };
    let Some(existing) = existing else {
        return Ok(());
    };
    let resolved = match std::fs::canonicalize(existing) {
        Ok(canonical) => canonical,
        Err(_) => existing
            .parent()
            .and_then(|p| std::fs::canonicalize(p).ok())
            .unwrap_or_else(|| existing.to_path_buf()),
    };
    {
        let active = ACTIVE_STAGING_DIRS.lock().unwrap();
        if active.iter().any(|stage| resolved.starts_with(stage)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "refusing to publish {} inside an active staging directory",
                    target.display()
                ),
            ));
        }
    }
    for anc in resolved.ancestors() {
        let is_stage_name = anc
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.to_ascii_lowercase().starts_with(STAGING_PREFIX));
        if is_stage_name && has_staging_owner_file(anc) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "refusing to publish {} inside a staging directory",
                    target.display()
                ),
            ));
        }
    }
    Ok(())
}

enum RenameNoReplace {
    Renamed,
    Exists,
    #[cfg(not(windows))]
    Unsupported,
}

fn try_rename_noreplace(src: &Path, dst: &Path) -> io::Result<RenameNoReplace> {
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
            return Ok(RenameNoReplace::Renamed);
        }
        let err = io::Error::last_os_error();
        if is_existing_entry_error(&err, dst) {
            return Ok(RenameNoReplace::Exists);
        }
        if err.raw_os_error().is_some_and(|code| {
            code == libc::ENOTSUP
                || code == libc::EOPNOTSUPP
                || code == libc::ENOSYS
                || code == libc::EINVAL
        }) {
            return Ok(RenameNoReplace::Unsupported);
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
            return Ok(RenameNoReplace::Renamed);
        }
        let err = io::Error::last_os_error();
        if is_existing_entry_error(&err, dst) {
            return Ok(RenameNoReplace::Exists);
        }
        if err.raw_os_error().is_some_and(|code| {
            code == libc::EINVAL
                || code == libc::ENOSYS
                || code == libc::ENOTSUP
                || code == libc::EOPNOTSUPP
        }) {
            return Ok(RenameNoReplace::Unsupported);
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
            return Ok(RenameNoReplace::Renamed);
        }
        let err = io::Error::last_os_error();
        if is_existing_entry_error(&err, dst) {
            return Ok(RenameNoReplace::Exists);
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
        Ok(RenameNoReplace::Unsupported)
    }
}

fn copy_reader_with_cancel(
    src: &mut std::fs::File,
    dst: &mut std::fs::File,
    cancel: Option<&CancelSignal>,
) -> io::Result<()> {
    let mut buf = [0u8; 64 * 1024];
    loop {
        if cancel.is_some_and(CancelSignal::is_cancelled) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])?;
    }
    dst.flush()
}

pub(crate) fn probe_atomic_noreplace_in_dir(stage_dir: &Path) -> io::Result<()> {
    let probe_src = stage_dir.join(".probe-src");
    let probe_dst = stage_dir.join(".probe-dst");
    drop(
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe_src)?,
    );
    let result = match std::fs::hard_link(&probe_src, &probe_dst) {
        Ok(()) => Ok(()),
        Err(_) => match try_rename_noreplace(&probe_src, &probe_dst) {
            Ok(RenameNoReplace::Renamed | RenameNoReplace::Exists) => Ok(()),
            #[cfg(not(windows))]
            Ok(RenameNoReplace::Unsupported) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "destination filesystem does not support atomic no-replace publication in {}",
                    stage_dir.display()
                ),
            )),
            Err(err) => Err(err),
        },
    };
    let _ = std::fs::remove_file(&probe_src);
    let _ = std::fs::remove_file(&probe_dst);
    result
}

fn copy_file_with_cancel(
    src_path: &Path,
    dst: &mut std::fs::File,
    cancel: Option<&CancelSignal>,
) -> io::Result<()> {
    let mut src = std::fs::File::open(src_path)?;
    copy_reader_with_cancel(&mut src, dst, cancel)
}

pub(crate) fn stage_payload_on_target_fs(
    staged_path: &Path,
    target_parent: &Path,
    target: &Path,
    id: &str,
    records_dir: Option<&Path>,
    cancel: Option<&CancelSignal>,
) -> io::Result<(StagingDir, PathBuf)> {
    let local_stage =
        StagingDir::create_in_parent_sync(target_parent, id, &[target.to_path_buf()], records_dir)?;
    let local_payload = local_stage.file_path(0);
    let mut dst = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&local_payload)?;
    copy_file_with_cancel(staged_path, &mut dst, cancel)?;
    risuko_util::sync_all(&dst)?;
    drop(dst);
    Ok((local_stage, local_payload))
}

fn try_publish_file_fallback_inner(
    staged_path: &Path,
    candidate: &Path,
    cancel: Option<&CancelSignal>,
) -> io::Result<bool> {
    if cancel.is_some_and(CancelSignal::is_cancelled) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    match try_rename_noreplace(staged_path, candidate) {
        Ok(RenameNoReplace::Renamed) => Ok(true),
        Ok(RenameNoReplace::Exists) => Ok(false),
        Err(err) => Err(err),
        #[cfg(not(windows))]
        Ok(RenameNoReplace::Unsupported) => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "destination filesystem does not support atomic no-replace publication for {}",
                candidate.display()
            ),
        )),
    }
}

#[cfg(test)]
fn try_publish_file_fallback_sync(staged_path: &Path, candidate: &Path) -> io::Result<bool> {
    try_publish_file_fallback_inner(staged_path, candidate, None)
}

fn try_publish_file_inner(
    staged_path: &Path,
    candidate: &Path,
    cancel: Option<&CancelSignal>,
) -> io::Result<bool> {
    if cancel.is_some_and(CancelSignal::is_cancelled) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    match std::fs::hard_link(staged_path, candidate) {
        Ok(()) => {
            let _ = std::fs::remove_file(staged_path);
            Ok(true)
        }
        Err(err) if is_existing_entry_error(&err, candidate) => Ok(false),
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::CrossesDevices
            ) =>
        {
            Err(err)
        }
        Err(_) => try_publish_file_fallback_inner(staged_path, candidate, cancel),
    }
}

fn publish_staged_file_with_candidates(
    staged_path: &Path,
    target: &Path,
    cancel: Option<&CancelSignal>,
) -> io::Result<PathBuf> {
    if try_publish_file_inner(staged_path, target, cancel)? {
        return Ok(target.to_path_buf());
    }
    let parent = target.parent().map(Path::to_path_buf).unwrap_or_default();
    let stem = target
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let ext = target
        .extension()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty());
    for n in 1..=9999 {
        let name = match &ext {
            Some(ext) => format!("{stem} ({n}).{ext}"),
            None => format!("{stem} ({n})"),
        };
        let candidate = parent.join(name);
        if try_publish_file_inner(staged_path, &candidate, cancel)? {
            return Ok(candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("too many colliding files for {}", target.display()),
    ))
}

fn publish_staged_file_sync(
    staged_path: &Path,
    target: PathBuf,
    id: &str,
    records_dir: Option<&Path>,
    cancel: Option<&CancelSignal>,
) -> io::Result<PathBuf> {
    validate_publish_target(&target)?;
    match publish_staged_file_with_candidates(staged_path, &target, cancel) {
        Ok(published) => Ok(published),
        Err(err) if err.kind() == io::ErrorKind::CrossesDevices => {
            let parent = target
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let (_local_stage, local_payload) =
                stage_payload_on_target_fs(staged_path, parent, &target, id, records_dir, cancel)?;
            let published = publish_staged_file_with_candidates(&local_payload, &target, cancel)?;
            let _ = std::fs::remove_file(staged_path);
            Ok(published)
        }
        Err(err) => Err(err),
    }
}

pub(crate) async fn publish_staged_files(
    staged_entries: Vec<(PathBuf, PathBuf)>,
    id: String,
    records_dir: Option<PathBuf>,
    cancel: Arc<CancelSignal>,
) -> Result<bool> {
    let staged_paths: Vec<_> = staged_entries
        .iter()
        .map(|(path, _)| path.clone())
        .collect();
    // Windows cannot remove a file from a FAT drive while a flush still holds it open
    let abort = (!cfg!(windows)).then(|| Arc::clone(&cancel));
    let stop = Arc::clone(&cancel);
    let flushed = run_bounded_groups(staged_paths, FLUSH_JOBS, abort, move |path| {
        let stop = Arc::clone(&stop);
        async move {
            if !stop.is_cancelled() {
                tokio::task::spawn_blocking(move || risuko_util::sync_path(&path)).await??;
            }
            Ok(())
        }
    })
    .await;
    if cancel.is_cancelled() {
        return Ok(false);
    }
    flushed.context("failed to flush received file")?;
    tokio::task::spawn_blocking(move || -> io::Result<bool> {
        let mut created_dirs: HashSet<PathBuf> = HashSet::new();
        for (staged_path, target) in staged_entries {
            if cancel.is_cancelled() {
                return Ok(false);
            }
            validate_publish_target(&target)?;
            if let Some(parent) = target.parent() {
                if !parent.as_os_str().is_empty() && !created_dirs.contains(parent) {
                    if !parent.is_dir() {
                        std::fs::create_dir_all(parent)?;
                    }
                    created_dirs.insert(parent.to_path_buf());
                }
            }
            if cancel.is_cancelled() {
                return Ok(false);
            }
            match publish_staged_file_sync(
                &staged_path,
                target,
                &id,
                records_dir.as_deref(),
                Some(&cancel),
            ) {
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::Interrupted && cancel.is_cancelled() => {
                    return Ok(false);
                }
                Err(err) => return Err(err),
            }
        }
        Ok(true)
    })
    .await
    .context("staged file publication task failed")?
    .context("failed to publish received file")
}

async fn export_hash_group(
    blobs: &Blobs,
    hash: Hash,
    staged_paths: Vec<PathBuf>,
    cancel: Option<Arc<CancelSignal>>,
) -> Result<()> {
    for staged_path in staged_paths {
        if cancel.as_deref().is_some_and(CancelSignal::is_cancelled) {
            anyhow::bail!("cancelled");
        }
        let export = export_staged_file(blobs, hash, staged_path);
        if let Some(cancel) = cancel.as_deref() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => anyhow::bail!("cancelled"),
                res = export => {
                    res?;
                }
            }
        } else {
            export.await?;
        }
    }
    Ok(())
}

async fn export_staged_file(blobs: &Blobs, hash: Hash, target: PathBuf) -> Result<()> {
    let export = |mode| {
        blobs.export_with_opts(ExportOptions {
            hash,
            mode,
            target: target.clone(),
        })
    };
    // iroh-blobs 0.104 only copies on error 18, Windows reports another drive as 17
    if export(ExportMode::TryReference).await.is_err() {
        export(ExportMode::Copy).await?;
    }
    Ok(())
}

async fn run_bounded_groups<T, F, Fut>(
    groups: impl IntoIterator<Item = T>,
    concurrency: usize,
    cancel: Option<Arc<CancelSignal>>,
    mut run_group: F,
) -> Result<()>
where
    F: FnMut(T) -> Fut,
    Fut: std::future::Future<Output = Result<()>> + Send + 'static,
{
    let concurrency = concurrency.max(1);
    let mut iter = groups.into_iter();
    let mut set = tokio::task::JoinSet::new();

    for _ in 0..concurrency {
        if cancel.as_deref().is_some_and(CancelSignal::is_cancelled) {
            set.shutdown().await;
            anyhow::bail!("cancelled");
        }
        let Some(group) = iter.next() else {
            break;
        };
        set.spawn(run_group(group));
    }

    loop {
        let next = if let Some(cancel) = cancel.as_deref() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    set.shutdown().await;
                    anyhow::bail!("cancelled");
                }
                res = set.join_next() => res,
            }
        } else {
            set.join_next().await
        };
        let Some(res) = next else {
            break;
        };
        match res {
            Ok(Ok(())) => {
                if cancel.as_deref().is_some_and(CancelSignal::is_cancelled) {
                    set.shutdown().await;
                    anyhow::bail!("cancelled");
                }
                if let Some(group) = iter.next() {
                    set.spawn(run_group(group));
                }
            }
            Ok(Err(err)) => {
                set.shutdown().await;
                return Err(err);
            }
            Err(err) => {
                set.shutdown().await;
                return Err(err.into());
            }
        }
    }

    Ok(())
}

pub(crate) async fn export_staged_groups(
    store: &Store,
    planned_exports: Vec<(Hash, PathBuf)>,
    concurrency: usize,
    cancel: Option<Arc<CancelSignal>>,
) -> Result<()> {
    let groups = group_targets_by_hash(planned_exports);
    if groups.len() <= 1 {
        if let Some((child, staged_paths)) = groups.into_iter().next() {
            export_hash_group(store.blobs(), child, staged_paths, cancel).await?;
        }
        return Ok(());
    }

    run_bounded_groups(
        groups,
        concurrency,
        cancel.clone(),
        |(child, staged_paths)| {
            let blobs = store.blobs().clone();
            let cancel = cancel.clone();
            async move { export_hash_group(&blobs, child, staged_paths, cancel).await }
        },
    )
    .await
}

fn group_targets_by_hash<T>(items: Vec<(Hash, T)>) -> Vec<(Hash, Vec<T>)> {
    let mut groups: Vec<(Hash, Vec<T>)> = Vec::new();
    let mut by_hash: HashMap<Hash, usize> = HashMap::new();
    for (hash, target) in items {
        if let Some(&idx) = by_hash.get(&hash) {
            groups[idx].1.push(target);
        } else {
            by_hash.insert(hash, groups.len());
            groups.push((hash, vec![target]));
        }
    }
    groups
}

#[cfg(test)]
mod tests;
