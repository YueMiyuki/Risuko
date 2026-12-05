use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Par2Outcome {
    Verified,
    Repaired,
    MissingParity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Par2Report {
    pub outcome: Par2Outcome,
    pub recovered_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CleanupMode {
    KeepAll,
    #[serde(alias = "delete-par2-and-archives", alias = "delete-par2-and-volumes")]
    DeletePar2,
}

impl CleanupMode {
    pub fn from_setting(value: Option<&str>) -> Self {
        match value.unwrap_or_default() {
            // the retired archive-volume choice only ever deleted parity files
            "delete-par2" | "delete-par2-and-volumes" | "delete-par2-and-archives" => {
                Self::DeletePar2
            }
            _ => Self::KeepAll,
        }
    }
}

pub fn cleanup_after_success(
    mode: CleanupMode,
    verified_success: bool,
    par2_files: &[PathBuf],
) -> io::Result<()> {
    if verified_success && mode == CleanupMode::DeletePar2 {
        remove_existing(par2_files)?;
    }
    Ok(())
}

fn remove_existing(paths: &[PathBuf]) -> io::Result<()> {
    for path in paths {
        if path.exists() {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn cleanup_is_success_gated() {
        let dir = tempdir().unwrap();
        let par2 = dir.path().join("x.par2");
        fs::write(&par2, b"x").unwrap();
        cleanup_after_success(CleanupMode::DeletePar2, false, std::slice::from_ref(&par2)).unwrap();
        assert!(par2.exists());
        cleanup_after_success(CleanupMode::DeletePar2, true, std::slice::from_ref(&par2)).unwrap();
        assert!(!par2.exists());
    }

    #[test]
    fn keeping_everything_removes_nothing() {
        let dir = tempdir().unwrap();
        let par2 = dir.path().join("release.vol00+01.par2");
        fs::write(&par2, b"input").unwrap();
        cleanup_after_success(CleanupMode::KeepAll, true, std::slice::from_ref(&par2)).unwrap();
        assert!(par2.exists());
    }

    #[test]
    fn the_retired_archive_choice_is_read_as_parity_only() {
        for retired in ["delete-par2-and-archives", "delete-par2-and-volumes"] {
            assert_eq!(
                CleanupMode::from_setting(Some(retired)),
                CleanupMode::DeletePar2
            );
            assert_eq!(
                serde_json::from_str::<CleanupMode>(&format!("\"{retired}\"")).unwrap(),
                CleanupMode::DeletePar2
            );
        }
        assert_eq!(
            CleanupMode::from_setting(Some("delete-par2")),
            CleanupMode::DeletePar2
        );
        assert_eq!(
            CleanupMode::from_setting(Some("unknown")),
            CleanupMode::KeepAll
        );
        assert_eq!(CleanupMode::from_setting(None), CleanupMode::KeepAll);
    }
}
