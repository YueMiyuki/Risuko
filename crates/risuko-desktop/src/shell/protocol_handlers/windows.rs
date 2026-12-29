use windows_registry::{CURRENT_USER, LOCAL_MACHINE};

pub const RESET_BY_INSTALLER: bool = true;

pub fn supported() -> bool {
    true
}

fn key_points_to_exe(root: &windows_registry::Key, scheme: &str, exe_lower: &str) -> bool {
    let path = format!("Software\\Classes\\{scheme}\\shell\\open\\command");
    root.open(&path)
        .ok()
        .and_then(|k| k.get_string("").ok())
        .is_some_and(|cmd| cmd.to_ascii_lowercase().contains(exe_lower))
}

pub fn default_check() -> fn(&str) -> bool {
    is_default
}

pub fn is_default(scheme: &str) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe_lower = exe.to_string_lossy().to_ascii_lowercase();
    key_points_to_exe(CURRENT_USER, scheme, &exe_lower)
        || key_points_to_exe(LOCAL_MACHINE, scheme, &exe_lower)
}

pub fn set_default(scheme: &str, enabled: bool) -> Result<(), String> {
    let base = format!("Software\\Classes\\{scheme}");
    if !enabled {
        if !is_default(scheme) {
            return Ok(());
        }
        if CURRENT_USER.open(&base).is_ok() {
            CURRENT_USER.remove_tree(&base).map_err(|e| e.to_string())?;
        }
        if is_default(scheme) {
            return Err(format!(
                "{scheme} links are registered for all users and need an administrator to change"
            ));
        }
        return Ok(());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let key = CURRENT_USER.create(&base).map_err(|e| e.to_string())?;
    key.set_string("", format!("URL:{scheme} Protocol"))
        .map_err(|e| e.to_string())?;
    key.set_string("URL Protocol", "")
        .map_err(|e| e.to_string())?;
    let icon_key = CURRENT_USER
        .create(format!("{base}\\DefaultIcon"))
        .map_err(|e| e.to_string())?;
    icon_key
        .set_string("", format!("\"{}\",0", exe.display()))
        .map_err(|e| e.to_string())?;
    let cmd_key = CURRENT_USER
        .create(format!("{base}\\shell\\open\\command"))
        .map_err(|e| e.to_string())?;
    cmd_key
        .set_string("", format!("\"{}\" \"%1\"", exe.display()))
        .map_err(|e| e.to_string())
}
