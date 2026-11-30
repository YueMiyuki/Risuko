use serde::Serialize;
use serde_json::Value;
use tauri::{Manager, State};

use crate::state::AppState;

const RETIRED_LIST_KEY: &str = "saved-credentials";

#[derive(Serialize)]
pub struct VaultStatus {
    pub enabled: bool,
    pub backend: &'static str,
}

#[tauri::command(async)]
pub fn vault_status(state: State<'_, AppState>) -> VaultStatus {
    VaultStatus {
        enabled: state.vault.enabled(),
        backend: "os-keychain",
    }
}

fn retired_keychain_ids(list: Option<&Value>) -> Vec<String> {
    list.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| entry.get("vaulted").and_then(Value::as_bool) == Some(true))
        .filter_map(|entry| entry.get("id")?.as_str().map(str::to_string))
        .collect()
}

// earlier versions kept a second copy of each FTP and SFTP destination login that nothing read
pub fn retire_saved_credentials(app: tauri::AppHandle) {
    std::thread::spawn(move || {
        let state = app.state::<AppState>();
        let ids = match state.config.lock() {
            Ok(config) => match config.get_user_config().get(RETIRED_LIST_KEY) {
                Some(list) => retired_keychain_ids(Some(list)),
                None => return,
            },
            Err(_) => return,
        };
        if !ids.is_empty() && !state.vault.enabled() {
            return;
        }
        for id in &ids {
            if let Err(error) = state.vault.remove(id) {
                tracing::warn!("Could not remove a retired keychain entry, will retry: {error}");
                return;
            }
        }
        let removed = state
            .config
            .lock()
            .map_err(|_| "configuration lock poisoned".to_string())
            .and_then(|mut config| config.remove_user_config_key(RETIRED_LIST_KEY));
        if let Err(error) = removed {
            tracing::warn!("Could not drop the retired saved-credentials list: {error}");
        }
    });
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_entries_that_were_put_in_the_keychain_are_cleaned_up() {
        let list = json!([
            {"id": "a", "vaulted": true},
            {"id": "b", "vaulted": false, "ftpPasswd": "inline"},
            {"id": "c"},
            {"vaulted": true},
            "junk",
        ]);
        assert_eq!(retired_keychain_ids(Some(&list)), vec!["a".to_string()]);
        assert!(retired_keychain_ids(Some(&json!("not a list"))).is_empty());
        assert!(retired_keychain_ids(None).is_empty());
    }
}
