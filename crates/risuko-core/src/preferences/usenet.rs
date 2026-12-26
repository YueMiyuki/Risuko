use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsenetArchiveLimits {
    pub max_entries: u64,
    #[serde(alias = "maxTotalBytes")]
    pub max_expanded_bytes: u64,
    pub max_entry_bytes: u64,
    #[serde(alias = "maxRatio")]
    pub max_compression_ratio: u64,
    #[serde(alias = "minFreeBytes")]
    pub free_space_reserve_bytes: u64,
    #[serde(alias = "maxActiveSecs")]
    pub max_active_seconds: u64,
}

pub const DESKTOP_USENET_ARCHIVE_LIMITS: UsenetArchiveLimits = UsenetArchiveLimits {
    max_entries: 500_000,
    max_expanded_bytes: 2 * 1024 * 1024 * 1024 * 1024,
    max_entry_bytes: 512 * 1024 * 1024 * 1024,
    max_compression_ratio: 1000,
    free_space_reserve_bytes: 10 * 1024 * 1024 * 1024,
    max_active_seconds: 6 * 3600,
};

pub const ANDROID_USENET_ARCHIVE_LIMITS: UsenetArchiveLimits = UsenetArchiveLimits {
    max_entries: 100_000,
    max_expanded_bytes: 256 * 1024 * 1024 * 1024,
    max_entry_bytes: 64 * 1024 * 1024 * 1024,
    max_compression_ratio: 1000,
    free_space_reserve_bytes: 2 * 1024 * 1024 * 1024,
    max_active_seconds: 2 * 3600,
};

pub fn default_usenet_archive_limits() -> UsenetArchiveLimits {
    #[cfg(target_os = "android")]
    {
        ANDROID_USENET_ARCHIVE_LIMITS
    }
    #[cfg(not(target_os = "android"))]
    {
        DESKTOP_USENET_ARCHIVE_LIMITS
    }
}

pub fn clamp_usenet_archive_limits(value: &Value, defaults: UsenetArchiveLimits) -> (Value, bool) {
    let Some(obj) = value.as_object() else {
        return (value.clone(), false);
    };
    let specs: [(&str, Option<&str>, u64); 6] = [
        ("maxEntries", None, defaults.max_entries),
        (
            "maxExpandedBytes",
            Some("maxTotalBytes"),
            defaults.max_expanded_bytes,
        ),
        ("maxEntryBytes", None, defaults.max_entry_bytes),
        (
            "maxCompressionRatio",
            Some("maxRatio"),
            defaults.max_compression_ratio,
        ),
        (
            "freeSpaceReserveBytes",
            Some("minFreeBytes"),
            defaults.free_space_reserve_bytes,
        ),
        (
            "maxActiveSeconds",
            Some("maxActiveSecs"),
            defaults.max_active_seconds,
        ),
    ];
    let mut out = obj.clone();
    let mut adjusted = false;
    for (key, alias, fallback) in specs {
        let raw = out.get(key).or_else(|| alias.and_then(|a| out.get(a)));
        let parsed = raw.and_then(|v| {
            v.as_u64().or_else(|| {
                v.as_f64()
                    .filter(|f| f.is_finite() && *f > 0.0)
                    .map(|f| f as u64)
            })
        });
        if let Some(a) = alias {
            out.remove(a);
        }
        match parsed {
            Some(v) if v > 0 && v <= fallback.saturating_mul(4) => {
                out.insert(key.to_string(), Value::from(v));
            }
            Some(v) if v > fallback.saturating_mul(4) => {
                out.insert(key.to_string(), Value::from(fallback.saturating_mul(4)));
                adjusted = true;
            }
            _ => {
                out.insert(key.to_string(), Value::from(fallback));
                adjusted = true;
            }
        }
    }
    (Value::Object(out), adjusted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clamps_usenet_archive_limits_to_four_times_default() {
        let (clamped, adjusted) = clamp_usenet_archive_limits(
            &json!({
                "maxEntries": 99_999_999u64,
                "maxTotalBytes": 500_000u64,
                "maxRatio": 0,
                "minFreeBytes": 1_000_000u64,
                "maxActiveSecs": 120u64
            }),
            ANDROID_USENET_ARCHIVE_LIMITS,
        );
        assert!(adjusted);
        assert_eq!(
            clamped["maxEntries"].as_u64(),
            Some(ANDROID_USENET_ARCHIVE_LIMITS.max_entries * 4)
        );
        assert_eq!(clamped["maxExpandedBytes"].as_u64(), Some(500_000));
        assert_eq!(
            clamped["maxCompressionRatio"].as_u64(),
            Some(ANDROID_USENET_ARCHIVE_LIMITS.max_compression_ratio)
        );
        assert_eq!(clamped["freeSpaceReserveBytes"].as_u64(), Some(1_000_000));
        assert_eq!(clamped["maxActiveSeconds"].as_u64(), Some(120));
        assert!(clamped.get("maxTotalBytes").is_none());
        assert!(clamped.get("maxRatio").is_none());
        assert!(clamped.get("minFreeBytes").is_none());
        assert!(clamped.get("maxActiveSecs").is_none());
    }
}
