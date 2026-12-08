use risuko_engine::engine::options::json_bool;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SeedingRule {
    FollowGlobal,
    Forever,
    CustomLimits {
        seed_ratio: f64,
        seed_time_minutes: u64,
    },
    NoSeed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedingState {
    pub rule: SeedingRule,
    pub ratio: f64,
    pub minutes: u64,
    pub in_place: bool,
    pub leftover: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GlobalSeedingKind {
    Off,
    Forever,
    Ratio,
    Minutes,
    Both,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalSeedingSummary {
    pub kind: GlobalSeedingKind,
    pub ratio: f64,
    pub minutes: u64,
}

fn read_limit(value: Option<&Value>) -> f64 {
    let parsed = value.and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
    });
    match parsed {
        Some(n) if n.is_finite() && n > 0.0 => n,
        _ => 0.0,
    }
}

fn read_minutes(value: Option<&Value>) -> u64 {
    read_limit(value).round() as u64
}

fn is_present(value: Option<&Value>) -> bool {
    value.is_some_and(|v| !v.is_null())
}

fn read_option<'a>(options: &'a Map<String, Value>, kebab: &str, camel: &str) -> Option<&'a Value> {
    options.get(kebab).or_else(|| options.get(camel))
}

impl SeedingRule {
    pub fn state_from_options(options: &Map<String, Value>) -> SeedingState {
        let in_place = read_option(options, "risuko-seed-in-place", "risukoSeedInPlace")
            .and_then(json_bool)
            .unwrap_or(false);
        if in_place {
            return SeedingState {
                rule: Self::Forever,
                ratio: 0.0,
                minutes: 0,
                in_place: true,
                leftover: false,
            };
        }
        let ratio_val = read_option(options, "seed-ratio", "seedRatio");
        let time_val = read_option(options, "seed-time", "seedTime");
        let keep_val = read_option(options, "keep-seeding", "keepSeeding");
        let ratio = read_limit(ratio_val);
        let minutes = read_minutes(time_val);
        let keep = keep_val.and_then(json_bool);
        if keep.is_none() {
            return SeedingState {
                rule: Self::FollowGlobal,
                ratio,
                minutes,
                in_place: false,
                leftover: is_present(time_val) || is_present(ratio_val),
            };
        }
        let rule = if ratio > 0.0 || minutes > 0 {
            Self::CustomLimits {
                seed_ratio: ratio,
                seed_time_minutes: minutes,
            }
        } else if keep == Some(true) {
            Self::Forever
        } else {
            Self::NoSeed
        };
        SeedingState {
            rule,
            ratio,
            minutes,
            in_place: false,
            leftover: false,
        }
    }

    pub fn from_options(options: &Map<String, Value>) -> Self {
        Self::state_from_options(options).rule
    }

    pub fn is_valid(&self) -> bool {
        match self {
            Self::CustomLimits {
                seed_ratio,
                seed_time_minutes,
            } => (seed_ratio.is_finite() && *seed_ratio > 0.0) || *seed_time_minutes > 0,
            Self::FollowGlobal | Self::Forever | Self::NoSeed => true,
        }
    }

    pub fn apply_to_options(&self, options: &mut Map<String, Value>) -> bool {
        if !self.is_valid() {
            return false;
        }
        match self {
            Self::FollowGlobal => {
                options.insert("keep-seeding".into(), Value::Null);
                options.insert("seed-ratio".into(), Value::Null);
                options.insert("seed-time".into(), Value::Null);
            }
            Self::Forever => {
                options.insert("keep-seeding".into(), Value::String("true".into()));
                options.insert("seed-ratio".into(), Value::String("0".into()));
                options.insert("seed-time".into(), Value::String("0".into()));
            }
            Self::CustomLimits {
                seed_ratio,
                seed_time_minutes,
            } => {
                let ratio = if seed_ratio.is_finite() && *seed_ratio > 0.0 {
                    *seed_ratio
                } else {
                    0.0
                };
                options.insert("keep-seeding".into(), Value::String("true".into()));
                options.insert("seed-ratio".into(), Value::String(format!("{ratio}")));
                options.insert(
                    "seed-time".into(),
                    Value::String(seed_time_minutes.to_string()),
                );
            }
            Self::NoSeed => {
                options.insert("keep-seeding".into(), Value::String("false".into()));
                options.insert("seed-ratio".into(), Value::String("0".into()));
                options.insert("seed-time".into(), Value::String("0".into()));
            }
        }
        true
    }
}

pub fn global_seeding_summary(config: &Value) -> GlobalSeedingSummary {
    let obj = config.as_object();
    let ratio = read_limit(obj.and_then(|m| read_option(m, "seed-ratio", "seedRatio")));
    let minutes = read_minutes(obj.and_then(|m| read_option(m, "seed-time", "seedTime")));
    let keep = obj
        .and_then(|m| read_option(m, "keep-seeding", "keepSeeding"))
        .and_then(json_bool)
        .unwrap_or(false)
        || ratio > 0.0
        || minutes > 0;
    let kind = if !keep {
        GlobalSeedingKind::Off
    } else if ratio > 0.0 && minutes > 0 {
        GlobalSeedingKind::Both
    } else if ratio > 0.0 {
        GlobalSeedingKind::Ratio
    } else if minutes > 0 {
        GlobalSeedingKind::Minutes
    } else {
        GlobalSeedingKind::Forever
    };
    GlobalSeedingSummary {
        kind,
        ratio,
        minutes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trips_seeding_rules() {
        for rule in [
            SeedingRule::FollowGlobal,
            SeedingRule::Forever,
            SeedingRule::NoSeed,
            SeedingRule::CustomLimits {
                seed_ratio: 2.5,
                seed_time_minutes: 120,
            },
            SeedingRule::CustomLimits {
                seed_ratio: 1.5,
                seed_time_minutes: 0,
            },
            SeedingRule::CustomLimits {
                seed_ratio: 0.0,
                seed_time_minutes: 30,
            },
        ] {
            let mut map = Map::new();
            assert!(rule.apply_to_options(&mut map));
            assert_eq!(SeedingRule::from_options(&map), rule);
        }

        let mut forever = Map::new();
        assert!(SeedingRule::Forever.apply_to_options(&mut forever));
        assert_eq!(forever.get("keep-seeding"), Some(&json!("true")));
        assert_eq!(forever.get("seed-ratio"), Some(&json!("0")));
        assert_eq!(forever.get("seed-time"), Some(&json!("0")));

        let mut custom = Map::new();
        assert!(SeedingRule::CustomLimits {
            seed_ratio: 2.0,
            seed_time_minutes: 60,
        }
        .apply_to_options(&mut custom));
        assert_eq!(custom.get("keep-seeding"), Some(&json!("true")));
        assert_eq!(custom.get("seed-ratio"), Some(&json!("2")));
        assert_eq!(custom.get("seed-time"), Some(&json!("60")));

        let mut invalid = Map::new();
        assert!(!SeedingRule::CustomLimits {
            seed_ratio: 0.0,
            seed_time_minutes: 0,
        }
        .apply_to_options(&mut invalid));

        let mut no_seed = Map::new();
        assert!(SeedingRule::NoSeed.apply_to_options(&mut no_seed));
        assert_eq!(no_seed.get("keep-seeding"), Some(&json!("false")));
        assert_eq!(no_seed.get("seed-ratio"), Some(&json!("0")));
        assert_eq!(no_seed.get("seed-time"), Some(&json!("0")));

        assert!(SeedingRule::FollowGlobal.apply_to_options(&mut forever));
        assert_eq!(forever.get("keep-seeding"), Some(&Value::Null));
        assert_eq!(forever.get("seed-ratio"), Some(&Value::Null));
        assert_eq!(forever.get("seed-time"), Some(&Value::Null));

        let mut leftover = Map::new();
        leftover.insert("seed-ratio".into(), json!("2.0"));
        let st = SeedingRule::state_from_options(&leftover);
        assert_eq!(st.rule, SeedingRule::FollowGlobal);
        assert!(st.leftover);
        assert_eq!(st.ratio, 2.0);

        let mut in_place = Map::new();
        in_place.insert("risuko-seed-in-place".into(), json!("true"));
        let st = SeedingRule::state_from_options(&in_place);
        assert!(st.in_place);
        assert_eq!(st.rule, SeedingRule::Forever);

        let summary = global_seeding_summary(&json!({
            "keep-seeding": true,
            "seed-ratio": 1.5,
            "seed-time": 60
        }));
        assert_eq!(summary.kind, GlobalSeedingKind::Both);
        assert_eq!(summary.ratio, 1.5);
        assert_eq!(summary.minutes, 60);
    }
}
