use serde_json::Value;
use std::path::{Component, Path};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveLimits {
    pub max_entries: u64,
    pub max_expanded_bytes: u64,
    pub max_entry_bytes: u64,
    pub max_compression_ratio: u64,
    pub free_space_reserve_bytes: u64,
    pub max_active_seconds: u64,
}

impl ArchiveLimits {
    pub const fn desktop_defaults() -> Self {
        Self {
            max_entries: 500_000,
            max_expanded_bytes: 2 * 1024 * 1024 * 1024 * 1024,
            max_entry_bytes: 512 * 1024 * 1024 * 1024,
            max_compression_ratio: 1000,
            free_space_reserve_bytes: 10 * 1024 * 1024 * 1024,
            max_active_seconds: 6 * 60 * 60,
        }
    }

    pub const fn android_defaults() -> Self {
        Self {
            max_entries: 100_000,
            max_expanded_bytes: 256 * 1024 * 1024 * 1024,
            max_entry_bytes: 64 * 1024 * 1024 * 1024,
            max_compression_ratio: 1000,
            free_space_reserve_bytes: 2 * 1024 * 1024 * 1024,
            max_active_seconds: 2 * 60 * 60,
        }
    }

    pub const fn platform_defaults() -> Self {
        if cfg!(target_os = "android") {
            Self::android_defaults()
        } else {
            Self::desktop_defaults()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveSafetyError {
    UnsafePath,
    HardCeiling,
}

pub fn validate_limits_override_value(
    defaults: ArchiveLimits,
    value: &Value,
) -> Result<ArchiveLimits, ArchiveSafetyError> {
    let object = value.as_object().ok_or(ArchiveSafetyError::HardCeiling)?;
    // Every limit but the free space reserve has to be set and at most four times the default
    let read = |key: &str, fallback: u64| -> Result<u64, ArchiveSafetyError> {
        let value = match object.get(key) {
            None => fallback,
            Some(value) => value.as_u64().ok_or(ArchiveSafetyError::HardCeiling)?,
        };
        if value == 0 || value > fallback.saturating_mul(4) {
            return Err(ArchiveSafetyError::HardCeiling);
        }
        Ok(value)
    };
    let free_space_reserve_bytes = match object.get("freeSpaceReserveBytes") {
        None => defaults.free_space_reserve_bytes,
        Some(value) => value
            .as_u64()
            .filter(|reserve| *reserve <= defaults.free_space_reserve_bytes)
            .ok_or(ArchiveSafetyError::HardCeiling)?,
    };
    Ok(ArchiveLimits {
        max_entries: read("maxEntries", defaults.max_entries)?,
        max_expanded_bytes: read("maxExpandedBytes", defaults.max_expanded_bytes)?,
        max_entry_bytes: read("maxEntryBytes", defaults.max_entry_bytes)?,
        max_compression_ratio: read("maxCompressionRatio", defaults.max_compression_ratio)?,
        free_space_reserve_bytes,
        max_active_seconds: read("maxActiveSeconds", defaults.max_active_seconds)?,
    })
}

pub fn validate_member_path(path: &str) -> Result<(), ArchiveSafetyError> {
    let normalized = path.trim_end_matches('/');
    let unsafe_path = normalized.is_empty()
        || normalized.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || Path::new(normalized).is_absolute()
        || Path::new(normalized)
            .components()
            .any(|part| matches!(part, Component::RootDir | Component::Prefix(_)))
        || normalized
            .split('/')
            .any(|part| part.is_empty() || part == "..")
        || path.split('/').any(risuko_util::is_windows_device_name);
    if unsafe_path {
        return Err(ArchiveSafetyError::UnsafePath);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn small() -> ArchiveLimits {
        ArchiveLimits {
            max_entries: 2,
            max_expanded_bytes: 100,
            max_entry_bytes: 80,
            max_compression_ratio: 10,
            free_space_reserve_bytes: 20,
            max_active_seconds: 60,
        }
    }

    #[test]
    fn rejects_unsafe_member_paths() {
        for path in [
            "../x",
            "/tmp/x",
            "C:/x",
            "a\\b",
            "CON.txt",
            "NUL ",
            "CON .txt",
            "a/\u{7f}b",
        ] {
            assert_eq!(
                validate_member_path(path),
                Err(ArchiveSafetyError::UnsafePath)
            );
        }
        assert!(validate_member_path("folder/file.txt").is_ok());
    }

    #[test]
    fn limits_up_to_four_times_the_default_are_accepted() {
        let check = |value| validate_limits_override_value(small(), &value);
        assert_eq!(check(json!({ "maxEntries": 8 })).unwrap().max_entries, 8);
        let reserve = check(json!({ "freeSpaceReserveBytes": 1 })).unwrap();
        assert_eq!(reserve.free_space_reserve_bytes, 1);
        for refused in [
            json!({ "maxEntries": 9 }),
            json!({ "maxEntries": 0 }),
            json!({ "maxEntries": -1 }),
            json!({ "maxEntries": "many" }),
            json!({ "freeSpaceReserveBytes": 21 }),
            json!([]),
        ] {
            assert_eq!(check(refused), Err(ArchiveSafetyError::HardCeiling));
        }
        // A key an older release stored
        assert_eq!(check(json!({ "maxNestingDepth": 4096 })), Ok(small()));
    }
}
