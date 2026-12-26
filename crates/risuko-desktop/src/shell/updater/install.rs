use std::path::Path;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::path::PathBuf;

pub(crate) fn install_and_relaunch_package(package: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        install_app_bundle(package)
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new(package)
            .args(["/S", "/RELAUNCH"])
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(target_os = "linux")]
    {
        install_appimage(package)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = package;
        Err("In-place updates are not supported on this platform".to_string())
    }
}

// Unpacks into a folder that is removed with the returned guard
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn unpack(
    archive: &Path,
    beside: &Path,
    extension: &str,
) -> Result<(tempfile::TempDir, PathBuf), String> {
    let stage = tempfile::tempdir_in(beside).map_err(|e| e.to_string())?;
    let status = std::process::Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(stage.path())
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("Failed to extract update archive".to_string());
    }
    let found = std::fs::read_dir(stage.path())
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(extension))
        })
        .ok_or_else(|| format!("The update archive holds no .{extension}"))?;
    Ok((stage, found))
}

#[cfg(target_os = "macos")]
fn install_app_bundle(package: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let current = exe
        .ancestors()
        .find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("app")))
        .ok_or("Current executable is not inside a macOS .app bundle")?;
    let parent = current
        .parent()
        .ok_or("Unable to determine application parent directory")?;
    let (_stage, unpacked) = unpack(package, parent, "app")?;
    let backup = parent.join(format!(".Risuko-backup-{}.app", std::process::id()));
    let _ = std::fs::remove_dir_all(&backup);
    std::fs::rename(current, &backup).map_err(|e| e.to_string())?;
    if let Err(err) = std::fs::rename(&unpacked, current) {
        let _ = std::fs::rename(&backup, current);
        return Err(err.to_string());
    }
    let _ = std::fs::remove_dir_all(&backup);
    let _ = std::fs::remove_file(package);
    std::process::Command::new("open")
        .arg("-n")
        .arg(current)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn install_appimage(package: &Path) -> Result<(), String> {
    use std::process::{Command, Stdio};

    let target = crate::shell::os_services::appimage()
        .ok_or("In-place Linux updates require an AppImage installation")?;
    let parent = target
        .parent()
        .ok_or("Unable to determine AppImage directory")?;
    let staged = parent.join(format!(".risuko-update-{}.AppImage", std::process::id()));
    let replaced = stage_appimage(package, parent, &staged)
        .and_then(|()| std::fs::rename(&staged, &target).map_err(|e| e.to_string()));
    if replaced.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    replaced?;
    let _ = std::fs::remove_file(package);
    Command::new(&target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

// Beside the target, so that the final rename replaces it in one step
#[cfg(target_os = "linux")]
fn stage_appimage(package: &Path, parent: &Path, staged: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt as _;

    if package.to_string_lossy().ends_with(".tar.gz") {
        let (_stage, unpacked) = unpack(package, parent, "AppImage")?;
        std::fs::rename(unpacked, staged).map_err(|e| e.to_string())?;
    } else if std::fs::rename(package, staged).is_err() {
        std::fs::copy(package, staged).map_err(|e| e.to_string())?;
    }
    let mut permissions = std::fs::metadata(staged)
        .map_err(|e| e.to_string())?
        .permissions();
    permissions.set_mode(permissions.mode() | 0o111);
    std::fs::set_permissions(staged, permissions).map_err(|e| e.to_string())
}
