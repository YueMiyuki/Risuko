use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum EngineMode {
    Max,
    Limit,
}

impl EngineMode {
    pub fn from_config(user_cfg: &Map<String, Value>) -> Self {
        match user_cfg.get("engine-mode").and_then(Value::as_str) {
            Some(s) if s.eq_ignore_ascii_case("LIMIT") => Self::Limit,
            _ => Self::Max,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Max => "MAX",
            Self::Limit => "LIMIT",
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Self::Max => Self::Limit,
            Self::Limit => Self::Max,
        }
    }
}

pub fn effective_global_speed_options(
    mode: EngineMode,
    system_cfg: &Map<String, Value>,
) -> Map<String, Value> {
    let mut opts = Map::new();
    match mode {
        EngineMode::Max => {
            opts.insert(
                "max-overall-download-limit".into(),
                Value::String("0".into()),
            );
            opts.insert("max-overall-upload-limit".into(), Value::String("0".into()));
            opts.insert("bt-upload-rate-limit".into(), Value::String("0".into()));
        }
        EngineMode::Limit => {
            let dl = system_cfg
                .get("max-overall-download-limit")
                .cloned()
                .unwrap_or_else(|| Value::String("0".into()));
            let ul = system_cfg
                .get("max-overall-upload-limit")
                .cloned()
                .unwrap_or_else(|| Value::String("0".into()));
            let bt_ul = system_cfg
                .get("bt-upload-rate-limit")
                .cloned()
                .unwrap_or_else(|| Value::String("0".into()));
            opts.insert("max-overall-download-limit".into(), dl);
            opts.insert("max-overall-upload-limit".into(), ul);
            opts.insert("bt-upload-rate-limit".into(), bt_ul);
        }
    }
    opts
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn max_mode_overrides_limits_with_zero() {
        let mut sys = Map::new();
        sys.insert("max-overall-download-limit".into(), json!("10M"));
        let max = effective_global_speed_options(EngineMode::Max, &sys);
        assert_eq!(max["max-overall-download-limit"], "0");
        assert_eq!(max["bt-upload-rate-limit"], "0");
        let lim = effective_global_speed_options(EngineMode::Limit, &sys);
        assert_eq!(lim["max-overall-download-limit"], "10M");
        assert_eq!(lim["bt-upload-rate-limit"], "0");

        let mut bt_only = Map::new();
        bt_only.insert("bt-upload-rate-limit".into(), json!("500K"));
        assert_eq!(
            effective_global_speed_options(EngineMode::Max, &bt_only)["bt-upload-rate-limit"],
            "0"
        );
        assert_eq!(
            effective_global_speed_options(EngineMode::Limit, &bt_only)["bt-upload-rate-limit"],
            "500K"
        );
    }
}
