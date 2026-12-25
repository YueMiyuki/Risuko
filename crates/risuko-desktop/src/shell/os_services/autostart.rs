const AUTOSTART_APP_NAME: &str = "Risuko";
const AUTOSTART_LOGIN_ARG: &str = "--opened-at-login=1";

#[cfg(target_os = "macos")]
mod platform {
    use std::path::{Path, PathBuf};

    use plist::{Dictionary, Value};

    use super::{AUTOSTART_APP_NAME, AUTOSTART_LOGIN_ARG};
    use crate::shell::os_services::current_app_executable;
    use crate::APP_IDENTIFIER;

    const BUNDLE_IDS: &str = "AssociatedBundleIdentifiers";

    fn plist_path() -> Result<PathBuf, String> {
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .ok_or_else(|| "HOME is not set".to_string())?;
        Ok(PathBuf::from(home)
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{AUTOSTART_APP_NAME}.plist")))
    }

    fn write_plist(file: &Path, mut agent: Dictionary) -> Result<(), String> {
        agent.insert(BUNDLE_IDS.into(), Value::Array(vec![APP_IDENTIFIER.into()]));
        let parent = file.parent().ok_or("Missing LaunchAgents directory")?;
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        plist::to_writer_xml(&mut temp, &agent).map_err(|e| e.to_string())?;
        temp.persist(file).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub(super) fn install(file: &Path, app_path: &str) -> Result<(), String> {
        let mut agent = Dictionary::new();
        agent.insert("Label".into(), AUTOSTART_APP_NAME.into());
        agent.insert(
            "ProgramArguments".into(),
            Value::Array(vec![app_path.into(), AUTOSTART_LOGIN_ARG.into()]),
        );
        agent.insert("RunAtLoad".into(), true.into());
        write_plist(file, agent)
    }

    pub(super) fn repair_plist(file: &Path) -> Result<(), String> {
        let agent: Dictionary = plist::from_file(file).map_err(|e| e.to_string())?;
        if agent.get("Label").and_then(Value::as_string) != Some(AUTOSTART_APP_NAME) {
            return Ok(());
        }
        match agent.get(BUNDLE_IDS) {
            None => (),
            Some(Value::Array(ids)) if ids.is_empty() => (),
            Some(_) => return Ok(()),
        }
        write_plist(file, agent)
    }

    pub(super) fn set(enabled: bool) -> Result<(), String> {
        let file = plist_path()?;
        if !enabled {
            if file.exists() {
                std::fs::remove_file(&file).map_err(|e| e.to_string())?;
            }
            return Ok(());
        }
        let exe = current_app_executable()?;
        if !exe.is_absolute() || !exe.exists() {
            return Err("executable path does not exist".to_string());
        }
        install(&file, &exe.to_string_lossy())
    }

    pub(super) fn is_enabled() -> bool {
        plist_path().is_ok_and(|path| path.exists())
    }

    pub(super) fn repair() -> Result<(), String> {
        repair_plist(&plist_path()?)
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::path::PathBuf;

    use super::{AUTOSTART_APP_NAME, AUTOSTART_LOGIN_ARG};
    use crate::shell::os_services::{current_app_executable, desktop_exec_argument};

    fn entry_path() -> Result<PathBuf, String> {
        let set = |name| std::env::var_os(name).filter(|v| !v.is_empty());
        let config = set("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| set("HOME").map(|home| PathBuf::from(home).join(".config")))
            .ok_or("cannot resolve XDG autostart directory")?;
        Ok(config
            .join("autostart")
            .join(format!("{AUTOSTART_APP_NAME}.desktop")))
    }

    pub(super) fn set(enabled: bool) -> Result<(), String> {
        let file = entry_path()?;
        if !enabled {
            if file.exists() {
                std::fs::remove_file(&file).map_err(|e| e.to_string())?;
            }
            return Ok(());
        }
        let program = desktop_exec_argument(&current_app_executable()?);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let content = format!(
            "[Desktop Entry]\n\
            Type=Application\n\
            Version=1.0\n\
            Name={AUTOSTART_APP_NAME}\n\
            Comment={AUTOSTART_APP_NAME} startup script\n\
            Exec={program} {AUTOSTART_LOGIN_ARG}\n\
            StartupNotify=false\n\
            Terminal=false"
        );
        std::fs::write(&file, content.as_bytes()).map_err(|e| e.to_string())
    }

    pub(super) fn is_enabled() -> bool {
        entry_path().is_ok_and(|path| path.exists())
    }

    // Entries written without quotes do not start a program whose path has a space
    pub(super) fn repair() -> Result<(), String> {
        let exe = current_app_executable()?;
        let broken = format!("Exec={} {AUTOSTART_LOGIN_ARG}", exe.display());
        let written = std::fs::read_to_string(entry_path()?).map_err(|e| e.to_string())?;
        if exe.to_string_lossy().contains(' ') && written.lines().any(|line| line == broken) {
            return set(true);
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use windows_registry::{Key, Type, CURRENT_USER, LOCAL_MACHINE};

    use super::{AUTOSTART_APP_NAME, AUTOSTART_LOGIN_ARG};
    use crate::shell::os_services::current_app_executable;

    const RUN_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
    const APPROVED_KEY: &str =
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    const APPROVED_ENABLED: [u8; 12] = [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

    fn is_not_found(code: i32) -> bool {
        code as u32 == 0x8007_0002
    }

    fn is_access_denied(code: i32) -> bool {
        code as u32 == 0x8007_0005
    }

    fn is_registered(root: &Key) -> bool {
        root.open(RUN_KEY)
            .and_then(|k| k.get_string(AUTOSTART_APP_NAME))
            .is_ok()
    }

    fn is_task_manager_approved(root: &Key) -> bool {
        match root
            .open(APPROVED_KEY)
            .and_then(|k| k.get_value(AUTOSTART_APP_NAME))
        {
            Ok(val) => {
                let bytes: &[u8] = &val;
                bytes.len() < 8 || bytes.iter().rev().take(8).all(|&b| b == 0)
            }
            Err(_) => true,
        }
    }

    fn remove_from(root: &Key) -> windows_registry::Result<()> {
        match root
            .options()
            .write()
            .open(RUN_KEY)
            .and_then(|k| k.remove_value(AUTOSTART_APP_NAME))
        {
            Ok(()) => Ok(()),
            Err(err) if is_not_found(err.code().0) => Ok(()),
            Err(err) => Err(err),
        }
    }

    pub(super) fn set(enabled: bool) -> Result<(), String> {
        if !enabled {
            match remove_from(LOCAL_MACHINE) {
                Ok(()) => {}
                Err(err) if is_access_denied(err.code().0) => {}
                Err(err) => return Err(err.to_string()),
            }
            return remove_from(CURRENT_USER).map_err(|e| e.to_string());
        }
        let exe = current_app_executable()?.to_string_lossy().to_string();
        let quoted = if exe.contains(' ') && !exe.starts_with('"') {
            format!("\"{exe}\"")
        } else {
            exe
        };
        let cmd = format!("{quoted} {AUTOSTART_LOGIN_ARG}");
        CURRENT_USER
            .create(RUN_KEY)
            .and_then(|k| k.set_string(AUTOSTART_APP_NAME, &cmd))
            .map_err(|e| e.to_string())?;
        if let Ok(key) = CURRENT_USER.options().write().open(APPROVED_KEY) {
            let _ = key.set_bytes(AUTOSTART_APP_NAME, Type::Bytes, &APPROVED_ENABLED);
        }
        Ok(())
    }

    pub(super) fn is_enabled() -> bool {
        (is_registered(LOCAL_MACHINE) || is_registered(CURRENT_USER))
            && is_task_manager_approved(LOCAL_MACHINE)
            && is_task_manager_approved(CURRENT_USER)
    }

    pub(super) fn repair() -> Result<(), String> {
        Ok(())
    }
}

pub fn set_autostart(enabled: bool) -> Result<(), String> {
    platform::set(enabled)
}

pub fn is_autostart_enabled() -> bool {
    platform::is_enabled()
}

pub fn sync_autostart(enabled: bool) -> Result<(), String> {
    if is_autostart_enabled() != enabled {
        set_autostart(enabled)
    } else if enabled {
        platform::repair()
    } else {
        Ok(())
    }
}

pub fn is_opened_at_login() -> bool {
    std::env::args_os().any(|arg| arg == AUTOSTART_LOGIN_ARG)
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_autostart_associates_app_and_escapes_path() {
        use plist::{Dictionary, Value};

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("LaunchAgents/Risuko.plist");
        let exe = "/Applications/R&D/Risuko.app/Contents/MacOS/Risuko";
        super::platform::install(&file, exe).unwrap();
        let agent: Dictionary = plist::from_file(file).unwrap();
        assert_eq!(agent["Label"], Value::from("Risuko"));
        assert_eq!(
            agent["AssociatedBundleIdentifiers"],
            Value::Array(vec!["app.risuko.Risuko".into()])
        );
        assert_eq!(
            agent["ProgramArguments"],
            Value::Array(vec![exe.into(), "--opened-at-login=1".into()])
        );
        assert_eq!(agent["RunAtLoad"], Value::from(true));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_autostart_repairs_only_missing_association_once() {
        use std::fs;
        use std::os::unix::fs::MetadataExt;

        use plist::{Dictionary, Value};

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Risuko.plist");
        for association in ["", "<key>AssociatedBundleIdentifiers</key><array></array>"] {
            let old = format!(
                r#"<plist version="1.0"><dict>
                <key>Label</key><string>Risuko</string>{association}
                <key>ProgramArguments</key><array>
                <string>/Applications/Risuko.app/Contents/MacOS/Risuko</string>
                <string>--opened-at-login=1</string></array>
                <key>RunAtLoad</key><true/><key>Disabled</key><true/>
                </dict></plist>"#
            );
            fs::write(&file, old).unwrap();
            let mut expected: Dictionary = plist::from_file(&file).unwrap();
            expected.insert(
                "AssociatedBundleIdentifiers".into(),
                Value::Array(vec!["app.risuko.Risuko".into()]),
            );
            super::platform::repair_plist(&file).unwrap();
            let repaired: Dictionary = plist::from_file(&file).unwrap();
            assert_eq!(repaired, expected);
            let inode = fs::metadata(&file).unwrap().ino();
            super::platform::repair_plist(&file).unwrap();
            assert_eq!(fs::metadata(&file).unwrap().ino(), inode);
        }
    }
}
