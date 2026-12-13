use std::collections::HashSet;
use std::sync::LazyLock;

use serde::Deserialize;

const CONFIG_KEYS_JSON: &str = include_str!("../../../src/shared/configKeys.json");
const SYNC_CATEGORIES_JSON: &str = include_str!("../../../src/shared/syncCategories.json");

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigKeysRegistry {
    pub user: Vec<String>,
    pub system: Vec<String>,
    pub startup_only: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncCategoryDef {
    pub id: String,
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncCategoriesRegistry {
    pub device_local_keys: Vec<String>,
    pub secret_sync_keys: Vec<String>,
    pub retired_sync_categories: Vec<String>,
    pub categories: Vec<SyncCategoryDef>,
}

pub static CONFIG_KEYS: LazyLock<ConfigKeysRegistry> = LazyLock::new(|| {
    serde_json::from_str(CONFIG_KEYS_JSON).expect("parse embedded configKeys.json")
});

pub static SYNC_REGISTRY: LazyLock<SyncCategoriesRegistry> = LazyLock::new(|| {
    serde_json::from_str(SYNC_CATEGORIES_JSON).expect("parse embedded syncCategories.json")
});

pub static EFFECTIVE_SYNC_CATEGORIES: LazyLock<Vec<SyncCategoryDef>> = LazyLock::new(|| {
    let mut cats = SYNC_REGISTRY.categories.clone();
    let categorized: HashSet<&str> = cats
        .iter()
        .flat_map(|c| c.keys.iter().map(String::as_str))
        .collect();
    let device_local: HashSet<&str> = SYNC_REGISTRY
        .device_local_keys
        .iter()
        .chain(SYNC_REGISTRY.secret_sync_keys.iter())
        .map(String::as_str)
        .collect();
    let misc: Vec<String> = CONFIG_KEYS
        .user
        .iter()
        .filter(|k| !categorized.contains(k.as_str()) && !device_local.contains(k.as_str()))
        .cloned()
        .collect();
    if !misc.is_empty() {
        cats.push(SyncCategoryDef {
            id: "misc".to_string(),
            keys: misc,
        });
    }
    cats
});

pub fn is_user_key(key: &str) -> bool {
    CONFIG_KEYS.user.iter().any(|k| k == key)
}

pub fn is_system_key(key: &str) -> bool {
    CONFIG_KEYS.system.iter().any(|k| k == key)
}

pub fn is_startup_only_key(key: &str) -> bool {
    CONFIG_KEYS.startup_only.iter().any(|k| k == key)
        || key == "engine-overrides"
        || key == "rpc-host"
}

pub fn categories_for_key(key: &str) -> Vec<String> {
    EFFECTIVE_SYNC_CATEGORIES
        .iter()
        .filter(|cat| cat.keys.iter().any(|k| k == key))
        .map(|cat| cat.id.clone())
        .collect()
}

pub fn all_sync_category_ids() -> Vec<String> {
    EFFECTIVE_SYNC_CATEGORIES
        .iter()
        .map(|cat| cat.id.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_registries_load_and_have_no_overlap() {
        let user: HashSet<&str> = CONFIG_KEYS.user.iter().map(String::as_str).collect();
        let system: HashSet<&str> = CONFIG_KEYS.system.iter().map(String::as_str).collect();
        assert!(user.is_disjoint(&system));
        for key in &CONFIG_KEYS.startup_only {
            assert!(system.contains(key.as_str()), "{key} not in system");
        }
        assert!(EFFECTIVE_SYNC_CATEGORIES.len() >= 20);
        assert_eq!(categories_for_key("theme"), vec!["appearance"]);
        assert_eq!(categories_for_key("color-scheme-light"), vec!["appearance"]);
        assert_eq!(categories_for_key("color-scheme-dark"), vec!["appearance"]);
        assert_eq!(
            categories_for_key("color-scheme-custom-dark"),
            vec!["appearance"]
        );
        assert_eq!(categories_for_key("locale"), vec!["language"]);
    }
}
