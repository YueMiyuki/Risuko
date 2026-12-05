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

impl SeedingRule {
    pub fn from_options(options: &Map<String, Value>) -> Self {
        let keep = options.get("keep-seeding").and_then(json_bool);
        let ratio = options
            .get("seed-ratio")
            .and_then(|v| {
                v.as_str()
                    .and_then(|s| s.trim().parse::<f64>().ok())
                    .or_else(|| v.as_f64())
            })
            .filter(|r| r.is_finite());
        let time = options.get("seed-time").and_then(|v| {
            v.as_str()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .or_else(|| v.as_u64())
        });
        if keep.is_none() && ratio.is_none() && time.is_none() {
            return Self::FollowGlobal;
        }
        let r = ratio.unwrap_or(0.0).max(0.0);
        let t = time.unwrap_or(0);
        if r > 0.0 || t > 0 {
            return Self::CustomLimits {
                seed_ratio: r,
                seed_time_minutes: t,
            };
        }
        if keep == Some(true) {
            Self::Forever
        } else {
            Self::NoSeed
        }
    }

    pub fn apply_to_options(&self, options: &mut Map<String, Value>) {
        match self {
            Self::FollowGlobal => {
                options.remove("keep-seeding");
                options.remove("seed-ratio");
                options.remove("seed-time");
            }
            Self::Forever => {
                options.insert("keep-seeding".into(), Value::Bool(true));
                options.insert("seed-ratio".into(), Value::String("0".into()));
                options.insert("seed-time".into(), Value::String("0".into()));
            }
            Self::CustomLimits {
                seed_ratio,
                seed_time_minutes,
            } => {
                options.insert("keep-seeding".into(), Value::Bool(false));
                options.insert("seed-ratio".into(), Value::String(format!("{seed_ratio}")));
                options.insert(
                    "seed-time".into(),
                    Value::String(seed_time_minutes.to_string()),
                );
            }
            Self::NoSeed => {
                options.insert("keep-seeding".into(), Value::Bool(false));
                options.insert("seed-ratio".into(), Value::String("0".into()));
                options.insert("seed-time".into(), Value::String("0".into()));
            }
        }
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
            rule.apply_to_options(&mut map);
            assert_eq!(SeedingRule::from_options(&map), rule);
        }

        let mut forever = Map::new();
        SeedingRule::Forever.apply_to_options(&mut forever);
        assert_eq!(forever.get("keep-seeding"), Some(&json!(true)));
        assert_eq!(forever.get("seed-ratio"), Some(&json!("0")));
        assert_eq!(forever.get("seed-time"), Some(&json!("0")));

        let mut no_seed = Map::new();
        SeedingRule::NoSeed.apply_to_options(&mut no_seed);
        assert_eq!(no_seed.get("keep-seeding"), Some(&json!(false)));
        assert_eq!(no_seed.get("seed-ratio"), Some(&json!("0")));
        assert_eq!(no_seed.get("seed-time"), Some(&json!("0")));

        SeedingRule::FollowGlobal.apply_to_options(&mut forever);
        assert!(forever.is_empty());

        let mut ratio_only = Map::new();
        ratio_only.insert("seed-ratio".into(), json!("2.0"));
        assert_eq!(
            SeedingRule::from_options(&ratio_only),
            SeedingRule::CustomLimits {
                seed_ratio: 2.0,
                seed_time_minutes: 0,
            }
        );

        let mut time_only = Map::new();
        time_only.insert("seed-time".into(), json!("45"));
        assert_eq!(
            SeedingRule::from_options(&time_only),
            SeedingRule::CustomLimits {
                seed_ratio: 0.0,
                seed_time_minutes: 45,
            }
        );
    }
}
