use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use super::config::{PostUploadAction, UploadSinkRecord};
use super::sink::Source;
use crate::engine::http::sync_directory;
use crate::engine::part_file::PART_SUFFIX;
use crate::engine::util::is_cross_device_error;

pub(super) async fn run(
    source: &Source,
    remote: &str,
    destination: &UploadSinkRecord,
) -> Result<(), String> {
    let path = &source.path;
    match destination.post_action {
        PostUploadAction::Keep => Ok(()),
        PostUploadAction::Trash => tokio::fs::remove_file(path)
            .await
            .map_err(|e| format!("{} could not be deleted: {e}", path.display())),
        PostUploadAction::Move => {
            let target = destination
                .move_target
                .as_deref()
                .ok_or("no folder to move the file to is set")?;
            let wanted = move_destination(target, remote, path);
            let path = path.clone();
            tokio::task::spawn_blocking(move || move_file(&path, &wanted))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| format!("the file could not be moved: {e}"))
        }
    }
}

fn move_destination(target: &Path, remote: &str, path: &Path) -> PathBuf {
    let mut destination = target.to_path_buf();
    destination.extend(
        Path::new(remote)
            .components()
            .filter(|part| matches!(part, Component::Normal(_))),
    );
    if destination == target {
        destination.extend(path.file_name());
    }
    destination
}

// Never writes over a file: a taken name gets " (n)"
fn move_file(path: &Path, wanted: &Path) -> Result<(), String> {
    if let Some(parent) = wanted.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let reserved = reserve(wanted)?;
    let Err(e) = std::fs::rename(path, &reserved) else {
        return Ok(());
    };
    let _ = std::fs::remove_file(&reserved);
    if !is_cross_device_error(&e) {
        return Err(format!(
            "rename {} -> {}: {e}",
            path.display(),
            reserved.display()
        ));
    }
    copy_to_other_drive(path, wanted)?;
    std::fs::remove_file(path).map_err(|e| format!("cleanup {}: {e}", path.display()))
}

fn create_new(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

fn reserve(wanted: &Path) -> Result<PathBuf, String> {
    let stem = wanted
        .file_stem()
        .and_then(|v| v.to_str())
        .unwrap_or("file");
    let extension = wanted.extension().and_then(|v| v.to_str());
    let mut candidate = wanted.to_path_buf();
    for index in 1..10_000u32 {
        match create_new(&candidate) {
            Ok(_) => return Ok(candidate),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("reserve {}: {e}", candidate.display())),
        }
        candidate = wanted.with_file_name(match extension {
            Some(extension) => format!("{stem} ({index}).{extension}"),
            None => format!("{stem} ({index})"),
        });
    }
    Err(format!("reserve {}: too many collisions", wanted.display()))
}

// A copy that a quit cuts short must not look like the finished file
fn copy_to_other_drive(path: &Path, wanted: &Path) -> Result<(), String> {
    const SUFFIX_BYTES: usize = 1 + 16 + PART_SUFFIX.len();
    let mut source = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let permissions = source.metadata().ok().map(|meta| meta.permissions());
    let name = wanted.file_name().unwrap_or_default().to_string_lossy();
    let stem = risuko_util::truncate_filename(&name, 255 - SUFFIX_BYTES);
    let staged = wanted.with_file_name(format!(
        "{stem}.{:016x}{PART_SUFFIX}",
        rand::random::<u64>()
    ));
    let mut stage = create_new(&staged).map_err(|e| format!("create {}: {e}", staged.display()))?;

    let finish = || -> Result<PathBuf, String> {
        std::io::copy(&mut source, &mut stage)
            .and_then(|_| risuko_util::sync_data(&stage))
            .map_err(|e| format!("copy {} -> {}: {e}", path.display(), staged.display()))?;
        drop(stage);
        let reserved = reserve(wanted)?;
        std::fs::rename(&staged, &reserved).map_err(|e| {
            let _ = std::fs::remove_file(&reserved);
            format!("rename {} -> {}: {e}", staged.display(), reserved.display())
        })?;
        Ok(reserved)
    };
    let placed = finish().inspect_err(|_| {
        let _ = std::fs::remove_file(&staged);
    })?;
    // Set last, so that a failed copy is never read-only and can be removed
    if let Some(permissions) = permissions {
        let _ = std::fs::set_permissions(&placed, permissions);
    }
    // The original goes next, so the new name has to survive a power cut
    if let Some(Err(e)) = placed.parent().map(sync_directory) {
        tracing::debug!("[upload] {e}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moved_file_keeps_its_folders_below_the_target_and_nothing_above() {
        let target = Path::new("/dst");
        let source = Path::new("/src/a/ep01.mkv");
        for (remote, moved) in [
            ("S01/ep01.mkv", "/dst/S01/ep01.mkv"),
            ("../../etc/x", "/dst/etc/x"),
            ("", "/dst/ep01.mkv"),
        ] {
            assert_eq!(
                move_destination(target, remote, source),
                PathBuf::from(moved)
            );
        }
    }

    #[test]
    fn a_copy_to_another_drive_gets_its_name_when_it_is_complete() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("out");
        std::fs::create_dir(&target).unwrap();
        for (name, text) in [
            ("a.txt", "new"),
            ("out/a.txt", "old"),
            ("out/a.txt.part", "p"),
        ] {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let names = || {
            let mut names: Vec<_> = std::fs::read_dir(&target)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };

        copy_to_other_drive(&dir.path().join("missing.txt"), &target.join("b.txt")).unwrap_err();
        assert_eq!(names(), ["a.txt", "a.txt.part"]);

        copy_to_other_drive(&dir.path().join("a.txt"), &target.join("a.txt")).unwrap();
        assert_eq!(names(), ["a (1).txt", "a.txt", "a.txt.part"]);
        let text = |name: &str| std::fs::read_to_string(target.join(name)).unwrap();
        assert_eq!(text("a (1).txt"), "new");
        assert_eq!(
            (text("a.txt"), text("a.txt.part")),
            ("old".into(), "p".into())
        );

        let long = format!("{}.txt", "n".repeat(251));
        let source = dir.path().join(&long);
        std::fs::write(&source, "long").unwrap();
        let writable = std::fs::metadata(&source).unwrap().permissions();
        let mut read_only = writable.clone();
        read_only.set_readonly(true);
        std::fs::set_permissions(&source, read_only).unwrap();
        copy_to_other_drive(&source, &target.join(&long)).unwrap();
        assert_eq!(text(&long), "long");
        for file in [source, target.join(&long)] {
            std::fs::set_permissions(file, writable.clone()).unwrap();
        }
    }
}
