use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Par2Outcome {
    Verified,
    Repaired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Par2Report {
    pub outcome: Par2Outcome,
    pub recovered_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupMode {
    KeepAll,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_retired_archive_choice_is_read_as_parity_only() {
        for value in [
            "delete-par2",
            "delete-par2-and-archives",
            "delete-par2-and-volumes",
        ] {
            assert_eq!(
                CleanupMode::from_setting(Some(value)),
                CleanupMode::DeletePar2
            );
        }
        assert_eq!(
            CleanupMode::from_setting(Some("unknown")),
            CleanupMode::KeepAll
        );
        assert_eq!(CleanupMode::from_setting(None), CleanupMode::KeepAll);
    }
}
