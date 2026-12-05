use std::path::PathBuf;

use risuko_engine::standalone::gui_config_dir;
use risuko_engine::traits::ConfigDirProvider;

const APP_IDENTIFIER: &str = "app.risuko.Risuko";

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub log_dir: PathBuf,
}

impl AppPaths {
    pub fn resolve_desktop() -> Self {
        let config_dir = gui_config_dir();
        let data_dir = desktop_data_dir(&config_dir);
        let cache_dir = desktop_cache_dir(&config_dir);
        let log_dir = desktop_log_dir(&data_dir);
        Self {
            config_dir,
            data_dir,
            cache_dir,
            log_dir,
        }
    }

    pub fn for_android(files_dir: PathBuf, cache_dir: PathBuf) -> Self {
        let config_dir = files_dir.clone();
        let data_dir = files_dir.clone();
        let log_dir = files_dir.join("logs");
        Self {
            config_dir,
            data_dir,
            cache_dir,
            log_dir,
        }
    }

    pub fn with_root(root: PathBuf) -> Self {
        Self {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
            log_dir: root.join("logs"),
        }
    }

    pub fn ensure_dirs(&self) -> Result<(), String> {
        for dir in [
            &self.config_dir,
            &self.data_dir,
            &self.cache_dir,
            &self.log_dir,
        ] {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
        }
        Ok(())
    }

    pub fn config_provider(&self) -> AppConfigDir {
        AppConfigDir {
            config_dir: self.config_dir.clone(),
        }
    }
}

pub struct AppConfigDir {
    config_dir: PathBuf,
}

impl ConfigDirProvider for AppConfigDir {
    fn config_dir(&self) -> PathBuf {
        self.config_dir.clone()
    }
}

fn desktop_data_dir(fallback: &std::path::Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(base) = directories::BaseDirs::new() {
            return base.data_dir().join(APP_IDENTIFIER);
        }
        fallback.to_path_buf()
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(base) = directories::BaseDirs::new() {
            return base.data_dir().join(APP_IDENTIFIER);
        }
        fallback.to_path_buf()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Some(base) = directories::BaseDirs::new() {
            return base.data_dir().join(APP_IDENTIFIER);
        }
        fallback.to_path_buf()
    }
}

fn desktop_cache_dir(fallback: &std::path::Path) -> PathBuf {
    if let Some(base) = directories::BaseDirs::new() {
        return base.cache_dir().join(APP_IDENTIFIER);
    }
    fallback.join("cache")
}

fn desktop_log_dir(data_dir: &std::path::Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(base) = directories::BaseDirs::new() {
            return base
                .home_dir()
                .join("Library")
                .join("Logs")
                .join(APP_IDENTIFIER);
        }
        data_dir.join("logs")
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(base) = directories::BaseDirs::new() {
            return base.data_local_dir().join(APP_IDENTIFIER).join("logs");
        }
        data_dir.join("logs")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Some(base) = directories::BaseDirs::new() {
            if let Some(state_dir) = base.state_dir() {
                return state_dir.join(APP_IDENTIFIER).join("logs");
            }
        }
        data_dir.join("logs")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_root_creates_expected_subdirectories() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(tmp.path().to_path_buf());
        paths.ensure_dirs().unwrap();
        assert!(paths.config_dir.is_dir());
        assert!(paths.data_dir.is_dir());
        assert!(paths.cache_dir.is_dir());
        assert!(paths.log_dir.is_dir());
        assert_eq!(paths.config_provider().config_dir(), paths.config_dir);
    }

    #[test]
    fn for_android_maps_files_and_cache() {
        let paths =
            AppPaths::for_android(PathBuf::from("/data/files"), PathBuf::from("/data/cache"));
        assert_eq!(paths.config_dir, PathBuf::from("/data/files"));
        assert_eq!(paths.data_dir, PathBuf::from("/data/files"));
        assert_eq!(paths.cache_dir, PathBuf::from("/data/cache"));
        assert_eq!(paths.log_dir, PathBuf::from("/data/files/logs"));
    }
}
