use crate::{
    stage::{Stage, STAGE_PREFIX},
    util::Cancel,
};
use anyhow::{Context as _, Result};
use iroh_blobs::{
    api::{
        blobs::{ExportMode, ExportOptions},
        Store,
    },
    Hash,
};
use n0_future::{stream, BufferedStreamExt as _, StreamExt as _, TryStreamExt};
use risuko_util::{is_taken, rename_noreplace};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
};

const FLUSH_JOBS: usize = 32;
const MAX_NUMBERED_NAMES: u32 = 9999;

// Files with the same content share a blob, so their exports run one after the other
pub(crate) async fn export(
    store: &Store,
    entries: Vec<(Hash, PathBuf)>,
    jobs: usize,
) -> Result<()> {
    let mut by_hash: HashMap<Hash, Vec<PathBuf>> = HashMap::new();
    let mut order = Vec::new();
    for (hash, target) in entries {
        let targets = by_hash.entry(hash).or_default();
        if targets.is_empty() {
            order.push(hash);
        }
        targets.push(target);
    }
    let exports = stream::iter(order)
        .map(|hash| {
            let targets = by_hash.remove(&hash).unwrap_or_default();
            async move {
                for target in targets {
                    export_one(store, hash, target).await?;
                }
                anyhow::Ok(())
            }
        })
        .buffered_unordered(jobs);
    TryStreamExt::try_collect(exports).await
}

async fn export_one(store: &Store, hash: Hash, target: PathBuf) -> Result<()> {
    let export = |mode| {
        store.blobs().export_with_opts(ExportOptions {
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

async fn flush(staged: Vec<PathBuf>, cancel: &Cancel) -> Result<()> {
    let flushes = stream::iter(staged)
        .map(|path| {
            let cancel = cancel.clone();
            tokio::task::spawn_blocking(move || {
                if cancel.is_cancelled() {
                    return Ok(());
                }
                risuko_util::sync_path(&path)
            })
        })
        .buffered_unordered(FLUSH_JOBS);
    let flushes = async {
        let done: Vec<io::Result<()>> = TryStreamExt::try_collect(flushes).await?;
        done.into_iter().collect::<io::Result<()>>()?;
        anyhow::Ok(())
    };
    // Windows cannot remove a file from a FAT drive while a flush still holds it open
    if cfg!(windows) {
        flushes.await
    } else {
        cancel.run(flushes).await.unwrap_or(Ok(()))
    }
}

// Moves each staged file into its place without replacing anything that is there
pub(crate) async fn publish(
    entries: Vec<(PathBuf, PathBuf)>,
    records_dir: &Path,
    cancel: &Cancel,
) -> Result<()> {
    let staged = entries.iter().map(|(staged, _)| staged.clone()).collect();
    flush(staged, cancel)
        .await
        .context("failed to flush received file")?;
    let records_dir = records_dir.to_path_buf();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || {
        for (staged, target) in entries {
            anyhow::ensure!(!cancel.is_cancelled(), "cancelled");
            place(&staged, &target, &records_dir, &cancel)
                .context("failed to publish received file")?;
        }
        Ok(())
    })
    .await
    .context("staged file publication task failed")?
}

fn place(staged: &Path, target: &Path, records_dir: &Path, cancel: &Cancel) -> io::Result<PathBuf> {
    let parent = target.parent().filter(|it| !it.as_os_str().is_empty());
    refuse_stage_targets(target)?;
    if let Some(parent) = parent {
        std::fs::create_dir_all(parent)?;
    }
    match move_to_free_name(staged, target) {
        // The folder is on another file system, so the file is copied next to its place first
        Err(err) if err.kind() == io::ErrorKind::CrossesDevices => {
            let stage = Stage::create(parent.unwrap_or(Path::new(".")), records_dir)?;
            let copy = stage.file(0);
            let mut from = std::fs::File::open(staged)?;
            let mut to = std::fs::File::create_new(&copy)?;
            copy_unless_cancelled(&mut from, &mut to, cancel)?;
            risuko_util::sync_all(&to)?;
            drop(to);
            let published = move_to_free_name(&copy, target)?;
            // Freed now: a large collection would otherwise be on the disks twice
            let _ = std::fs::remove_file(staged);
            Ok(published)
        }
        moved => moved,
    }
}

// An alias of a staging folder would get the file deleted with it
fn refuse_stage_targets(target: &Path) -> io::Result<()> {
    let existing = target
        .ancestors()
        .skip(1)
        .find(|it| std::fs::symlink_metadata(it).is_ok());
    let Some(resolved) = existing.and_then(|it| std::fs::canonicalize(it).ok()) else {
        return Ok(());
    };
    let is_stage = resolved.components().any(|part| {
        let part = part.as_os_str().to_string_lossy();
        part.to_ascii_lowercase().starts_with(STAGE_PREFIX)
    });
    if is_stage {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to publish {} inside a staging directory",
                target.display()
            ),
        ));
    }
    Ok(())
}

fn copy_unless_cancelled(
    from: &mut impl io::Read,
    to: &mut impl io::Write,
    cancel: &Cancel,
) -> io::Result<()> {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let count = from.read(&mut buf)?;
        if count == 0 {
            return to.flush();
        }
        to.write_all(&buf[..count])?;
    }
}

// False when the name is taken. Linking or renaming this way never replaces a file
fn move_if_free(from: &Path, to: &Path) -> io::Result<bool> {
    match std::fs::hard_link(from, to) {
        Ok(()) => {
            let _ = std::fs::remove_file(from);
            Ok(true)
        }
        Err(err) if is_taken(&err, to) => Ok(false),
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::CrossesDevices
            ) =>
        {
            Err(err)
        }
        // No hard links here, as on FAT
        Err(_) => match rename_noreplace(from, to) {
            Ok(()) => Ok(true),
            Err(err) if is_taken(&err, to) => Ok(false),
            Err(err) => Err(err),
        },
    }
}

fn numbered(path: &Path, n: u32) -> PathBuf {
    if n == 0 {
        return path.to_path_buf();
    }
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let extension = path
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    path.with_file_name(format!("{stem} ({n}){extension}"))
}

fn move_to_free_name(from: &Path, target: &Path) -> io::Result<PathBuf> {
    for n in 0..=MAX_NUMBERED_NAMES {
        let candidate = numbered(target, n);
        if move_if_free(from, &candidate)? {
            return Ok(candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("too many colliding files for {}", target.display()),
    ))
}

#[cfg(test)]
mod tests;
