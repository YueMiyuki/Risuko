use risuko_core::utils::speed_limit::EngineMode;
use risuko_core::RisukoCore;
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowStyle {
    Compact,
    Card,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Prefs(Value);

impl Prefs {
    pub fn load(core: &RisukoCore) -> Self {
        Self(core.get_config().unwrap_or_default())
    }

    pub fn with(&self, patch: &Map<String, Value>) -> Self {
        let mut all = self.0.clone();
        if let Some(all) = all.as_object_mut() {
            all.extend(patch.clone());
        }
        Self(all)
    }

    pub fn all(&self) -> &Value {
        &self.0
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.get(key)
    }

    pub fn on(&self, key: &str) -> bool {
        matches!(self.get(key), Some(Value::Bool(true)))
    }

    pub fn text(&self, key: &str) -> &str {
        self.get(key).and_then(Value::as_str).unwrap_or_default()
    }

    pub fn number(&self, key: &str) -> Option<i64> {
        match self.get(key)? {
            Value::Number(number) => number.as_i64(),
            Value::String(text) => text.trim().parse().ok(),
            Value::Null | Value::Bool(_) | Value::Array(_) | Value::Object(_) => None,
        }
    }

    pub fn list(&self, key: &str) -> Vec<String> {
        let items = self.get(key).and_then(Value::as_array);
        let texts = items.into_iter().flatten().filter_map(Value::as_str);
        texts.map(str::to_string).collect()
    }

    pub fn differs(&self, other: &Self, keys: &[&str]) -> bool {
        keys.iter().any(|key| self.get(key) != other.get(key))
    }

    pub fn terms_accepted(&self) -> bool {
        self.on("legal-accepted")
    }

    pub fn run_mode(&self) -> i64 {
        self.number("run-mode").unwrap_or(1)
    }

    pub fn row_style(&self) -> RowStyle {
        match self.text("task-list-style") {
            "compact" => RowStyle::Compact,
            _ => RowStyle::Card,
        }
    }

    pub fn engine_mode(&self) -> EngineMode {
        self.0
            .as_object()
            .map_or(EngineMode::Max, EngineMode::from_config)
    }
}
