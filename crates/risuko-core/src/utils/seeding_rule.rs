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

impl SeedingRule {
    pub fn from_options(options: &Map<String, Value>) -> Self {
        let ratio = options.get("seed-ratio").and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| v.as_f64())
        });
        let time = options.get("seed-time").and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<u64>().ok())
                .or_else(|| v.as_u64())
        });
        match (ratio, time) {
            (None, None) => Self::FollowGlobal,
            (Some(r), Some(t)) if r == 0.0 && t == 0 => Self::NoSeed,
            (Some(r), _) if r < 0.0 => Self::Forever,
            _ => Self::CustomLimits {
                seed_ratio: ratio.unwrap_or(1.0).max(0.0),
                seed_time_minutes: time.unwrap_or(60),
            },
        }
    }

    pub fn apply_to_options(&self, options: &mut Map<String, Value>) {
        match self {
            Self::FollowGlobal => {
                options.remove("seed-ratio");
                options.remove("seed-time");
            }
            Self::Forever => {
                options.insert("seed-ratio".into(), Value::String("-1".into()));
                options.insert("seed-time".into(), Value::String("0".into()));
            }
            Self::CustomLimits {
                seed_ratio,
                seed_time_minutes,
            } => {
                options.insert("seed-ratio".into(), Value::String(format!("{seed_ratio}")));
                options.insert(
                    "seed-time".into(),
                    Value::String(seed_time_minutes.to_string()),
                );
            }
            Self::NoSeed => {
                options.insert("seed-ratio".into(), Value::String("0".into()));
                options.insert("seed-time".into(), Value::String("0".into()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        ] {
            let mut map = Map::new();
            rule.apply_to_options(&mut map);
            assert_eq!(SeedingRule::from_options(&map), rule);
        }
    }
}
