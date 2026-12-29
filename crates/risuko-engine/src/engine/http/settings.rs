use std::time::Duration;

use serde_json::{Map, Value};

use super::verify::Integrity;
use crate::engine::falloc;
use crate::engine::options::json_bool;
use crate::engine::speed_limiter::parse_speed_limit;

const DEFAULT_SPLIT: u64 = 8;
const DEFAULT_MIN_SPLIT_SIZE: u64 = 1024 * 1024;
const DEFAULT_RETRIES: u64 = 5;
const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 60;
const DEFAULT_LOWEST_SPEED_TIMEOUT_SECS: u64 = 30;

pub(super) struct Settings {
    pub split: usize,
    pub per_server: usize,
    pub min_split: u64,
    pub max_retries: u32,
    pub is_inorder: bool,
    pub allocation: falloc::Mode,
    pub integrity: Integrity,
    pub uses_remote_time: bool,
    pub can_auto_rename: bool,
    pub idle: Option<Duration>,
    pub stall: Stall,
}

#[derive(Clone, Copy)]
pub(super) struct Stall {
    pub lowest_speed: u64,
    pub timeout: Duration,
}

impl Settings {
    pub(super) fn parse(options: &Map<String, Value>) -> Result<Self, String> {
        let number = |name: &str| options.get(name).and_then(number);
        let flag = |name: &str| options.get(name).and_then(json_bool);
        let split = number("split").unwrap_or(DEFAULT_SPLIT).max(1) as usize;
        let allocation = falloc::Mode::from_option(options.get("file-allocation"));
        Ok(Self {
            split,
            per_server: number("max-connection-per-server")
                .map_or(split, |count| count.max(1) as usize),
            min_split: options
                .get("min-split-size")
                .and_then(size)
                .unwrap_or(DEFAULT_MIN_SPLIT_SIZE)
                .max(1),
            max_retries: number("max-worker-retries")
                .unwrap_or(DEFAULT_RETRIES)
                .clamp(1, u64::from(u32::MAX)) as u32,
            is_inorder: options.get("uri-selector").and_then(Value::as_str) == Some("inorder"),
            allocation: match allocation {
                falloc::Mode::Falloc if cfg!(target_os = "android") => falloc::Mode::None,
                other => other,
            },
            integrity: Integrity::parse(options)?,
            uses_remote_time: flag("remote-time").unwrap_or(false),
            can_auto_rename: flag("auto-file-renaming").unwrap_or(true),
            idle: Some(seconds(options, "timeout", DEFAULT_IDLE_TIMEOUT_SECS))
                .filter(|limit| !limit.is_zero()),
            stall: Stall {
                lowest_speed: options
                    .get("lowest-speed-limit")
                    .map_or(0, parse_speed_limit),
                timeout: seconds(
                    options,
                    "lowest-speed-limit-timeout",
                    DEFAULT_LOWEST_SPEED_TIMEOUT_SECS,
                ),
            },
        })
    }
}

fn number(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

pub(super) fn seconds(options: &Map<String, Value>, name: &str, default: u64) -> Duration {
    Duration::from_secs(options.get(name).and_then(number).unwrap_or(default))
}

fn size(value: &Value) -> Option<u64> {
    if let Some(bytes) = value.as_u64() {
        return Some(bytes);
    }
    let text = value.as_str()?.trim();
    let unit = match text.bytes().last()? {
        b'K' | b'k' => 1 << 10,
        b'M' | b'm' => 1 << 20,
        b'G' | b'g' => 1 << 30,
        _ => 1,
    };
    let digits = if unit == 1 {
        text
    } else {
        &text[..text.len() - 1]
    };
    digits.trim().parse::<u64>().ok()?.checked_mul(unit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sizes_take_binary_suffixes() {
        for (text, bytes) in [
            ("1024", 1024),
            ("10K", 10 << 10),
            (" 2 m ", 2 << 20),
            ("1G", 1 << 30),
        ] {
            assert_eq!(size(&json!(text)), Some(bytes), "{text}");
        }
        for text in ["", "K", "1.5M", "abc"] {
            assert_eq!(size(&json!(text)), None, "{text}");
        }
    }
}
