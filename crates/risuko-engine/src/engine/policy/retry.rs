use std::time::Duration;

use serde_json::{Map, Value};

use super::{number, text};
use crate::engine::options::json_bool;

const MAX_DELAY: Duration = Duration::from_secs(15 * 60);
const PERMANENT_ERROR_CODES: &[&str] = &[
    "300", "301", "302", "400", "401", "502", "504", "505", "530", "531", "533", "534", "540",
    "541", "542", "550", "551", "552", "553", "554", "560", "570", "571", "572", "315",
];

pub fn is_permanent_error(code: Option<&str>) -> bool {
    code.is_some_and(|code| PERMANENT_ERROR_CODES.contains(&code.trim()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryRules {
    pub enabled: bool,
    interval_secs: u64,
    exponential: bool,
    max_attempts: u32,
}

impl RetryRules {
    pub fn from_config(user: &Map<String, Value>) -> Self {
        let interval = number(user, "auto-retry-interval").unwrap_or(5.0);
        let attempts = number(user, "auto-retry-max-attempts").filter(|n| *n >= 0.0);
        let strategy = text(user, "auto-retry-strategy").unwrap_or_default();
        Self {
            enabled: user.get("auto-retry").and_then(json_bool) == Some(true),
            interval_secs: interval.clamp(1.0, 300.0) as u64,
            exponential: strategy.trim().eq_ignore_ascii_case("exponential"),
            max_attempts: attempts.unwrap_or(5.0).min(1000.0) as u32,
        }
    }

    pub fn allows(&self, error_code: Option<&str>, attempts_so_far: u32) -> bool {
        self.enabled
            && !is_permanent_error(error_code)
            && (self.max_attempts == 0 || attempts_so_far < self.max_attempts)
    }

    pub fn delay(&self, attempt: u32) -> Duration {
        let doublings = if self.exponential {
            attempt.saturating_sub(1).min(20)
        } else {
            0
        };
        Duration::from_secs(self.interval_secs << doublings).min(MAX_DELAY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::defaults;
    use serde_json::json;

    fn rules(user: Value) -> RetryRules {
        RetryRules::from_config(user.as_object().unwrap())
    }

    #[test]
    fn settings_accept_text_and_stay_in_range() {
        let expected = |enabled, interval_secs, exponential, max_attempts| RetryRules {
            enabled,
            interval_secs,
            exponential,
            max_attempts,
        };
        assert_eq!(
            RetryRules::from_config(&defaults::user_defaults()),
            expected(false, 5, false, 5)
        );
        let as_text = json!({
            "auto-retry": "true",
            "auto-retry-interval": "7",
            "auto-retry-strategy": "Exponential",
            "auto-retry-max-attempts": "0",
        });
        assert_eq!(rules(as_text), expected(true, 7, true, 0));
        let too_small = json!({ "auto-retry-interval": 0, "auto-retry-max-attempts": 5000 });
        assert_eq!(rules(too_small), expected(false, 1, false, 1000));
        let nonsense = json!({ "auto-retry-interval": 9000, "auto-retry-max-attempts": "many" });
        assert_eq!(rules(nonsense), expected(false, 300, false, 5));
        let negative = json!({ "auto-retry-interval": "soon", "auto-retry-max-attempts": -2 });
        assert_eq!(rules(negative), expected(false, 5, false, 5));
    }

    #[test]
    fn a_retry_needs_the_setting_a_passing_error_and_attempts_left() {
        let twice = rules(json!({ "auto-retry": true, "auto-retry-max-attempts": 2 }));
        for code in [
            None,
            Some(""),
            Some("1"),
            Some("2"),
            Some("503"),
            Some("3150"),
        ] {
            assert!(twice.allows(code, 1), "{code:?}");
        }
        assert!(!twice.allows(Some("2"), 2));
        for code in PERMANENT_ERROR_CODES.iter().chain(&[" 401 "]) {
            assert!(!twice.allows(Some(code), 0), "{code}");
        }
        assert!(!rules(json!({})).allows(Some("2"), 0));
        let endless = rules(json!({ "auto-retry": true, "auto-retry-max-attempts": 0 }));
        assert!(endless.allows(Some("2"), 10_000));
    }

    #[test]
    fn the_exponential_strategy_doubles_the_delay_up_to_the_cap() {
        let secs = |strategy, interval, attempts: &[u32]| {
            let rules = rules(json!({
                "auto-retry-strategy": strategy,
                "auto-retry-interval": interval,
            }));
            let delays = attempts.iter().map(|n| rules.delay(*n).as_secs());
            delays.collect::<Vec<_>>()
        };
        assert_eq!(secs("static", 5, &[1, 2, 3]), [5, 5, 5]);
        assert_eq!(
            secs("exponential", 5, &[1, 2, 3, u32::MAX]),
            [5, 10, 20, 900]
        );
        assert_eq!(secs("exponential", 300, &[1, 2, 3]), [300, 600, 900]);
    }
}
