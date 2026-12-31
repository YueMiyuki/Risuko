use risuko_core::utils::speed_limit::EngineMode;
use risuko_core::RisukoCore;
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowStyle {
    Compact,
    Card,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarStyle {
    Modern,
    Classic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskToolbarStyle {
    Inline,
    Classic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskRowLayout {
    Modern,
    Classic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsNav {
    Sidebar,
    Tabs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutPreset {
    Default,
    Classic,
    Custom,
}

impl LayoutPreset {
    pub fn patch(self) -> Map<String, Value> {
        let classic = self == Self::Classic;
        Map::from_iter([
            (
                "ui-sidebar-style".to_string(),
                Value::from(if classic { "classic" } else { "modern" }),
            ),
            (
                "ui-task-toolbar".to_string(),
                Value::from(if classic { "classic" } else { "inline" }),
            ),
            (
                "ui-task-row-layout".to_string(),
                Value::from(if classic { "classic" } else { "modern" }),
            ),
            ("ui-task-pagination".to_string(), Value::from(classic)),
            (
                "ui-settings-nav".to_string(),
                Value::from(if classic { "tabs" } else { "sidebar" }),
            ),
            ("ui-chrome-borders".to_string(), Value::from(classic)),
        ])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiLayout {
    pub sidebar: SidebarStyle,
    pub task_toolbar: TaskToolbarStyle,
    pub task_row: TaskRowLayout,
    pub task_pagination: bool,
    pub task_page_size: usize,
    pub settings_nav: SettingsNav,
    pub chrome_borders: bool,
}

impl UiLayout {
    pub fn preset(self) -> LayoutPreset {
        match (
            self.sidebar,
            self.task_toolbar,
            self.task_row,
            self.task_pagination,
            self.settings_nav,
            self.chrome_borders,
        ) {
            (
                SidebarStyle::Modern,
                TaskToolbarStyle::Inline,
                TaskRowLayout::Modern,
                false,
                SettingsNav::Sidebar,
                false,
            ) => LayoutPreset::Default,
            (
                SidebarStyle::Classic,
                TaskToolbarStyle::Classic,
                TaskRowLayout::Classic,
                true,
                SettingsNav::Tabs,
                true,
            ) => LayoutPreset::Classic,
            _ => LayoutPreset::Custom,
        }
    }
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

    pub fn ui_layout(&self) -> UiLayout {
        let sidebar = match self.text("ui-sidebar-style") {
            "classic" => SidebarStyle::Classic,
            _ => SidebarStyle::Modern,
        };
        let task_toolbar = match self.text("ui-task-toolbar") {
            "classic" => TaskToolbarStyle::Classic,
            _ => TaskToolbarStyle::Inline,
        };
        let task_row = match self.text("ui-task-row-layout") {
            "classic" => TaskRowLayout::Classic,
            _ => TaskRowLayout::Modern,
        };
        let settings_nav = match self.text("ui-settings-nav") {
            "tabs" => SettingsNav::Tabs,
            _ => SettingsNav::Sidebar,
        };
        let page_size = self
            .number("ui-task-page-size")
            .and_then(|value| usize::try_from(value).ok())
            .filter(|value| matches!(value, 10 | 20 | 30 | 40 | 50))
            .unwrap_or(20);
        UiLayout {
            sidebar,
            task_toolbar,
            task_row,
            task_pagination: self.on("ui-task-pagination"),
            task_page_size: page_size,
            settings_nav,
            chrome_borders: self.on("ui-chrome-borders"),
        }
    }

    pub fn engine_mode(&self) -> EngineMode {
        self.0
            .as_object()
            .map_or(EngineMode::Max, EngineMode::from_config)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn layout_presets_round_trip_and_detect_custom_combinations() {
        let base = Prefs(json!({}));
        assert_eq!(base.ui_layout().preset(), LayoutPreset::Default);

        let classic = base.with(&LayoutPreset::Classic.patch());
        assert_eq!(classic.ui_layout().preset(), LayoutPreset::Classic);

        let mixed = classic.with(&Map::from_iter([(
            "ui-task-pagination".to_string(),
            Value::from(false),
        )]));
        assert_eq!(mixed.ui_layout().preset(), LayoutPreset::Custom);

        let restored = mixed.with(&LayoutPreset::Default.patch());
        assert_eq!(restored.ui_layout().preset(), LayoutPreset::Default);
    }
}
