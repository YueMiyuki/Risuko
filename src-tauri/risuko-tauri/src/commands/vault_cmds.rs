use serde::Serialize;
use serde_json::{json, Map, Value};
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

// what stays behind for a later try names keychain entries only, never a password
fn keychain_only(ids: &[String]) -> Value {
    Value::Array(
        ids.iter()
            .map(|id| json!({"id": id, "vaulted": true}))
            .collect(),
    )
}

fn remove_from_keychain(
    mut pending: Vec<String>,
    mut remove: impl FnMut(&str) -> Result<(), String>,
) -> Vec<String> {
    while let Some(id) = pending.first() {
        if let Err(error) = remove(id) {
            tracing::warn!("Could not remove a retired keychain entry, will retry: {error}");
            break;
        }
        pending.remove(0);
    }
    pending
}

#[derive(Debug, PartialEq)]
enum Leftover {
    Nothing,
    Rewrite(Value),
    AsIs,
}

fn leftover(list: &Value, pending: &[String]) -> Leftover {
    if pending.is_empty() {
        return Leftover::Nothing;
    }
    let kept = keychain_only(pending);
    if kept == *list {
        Leftover::AsIs
    } else {
        Leftover::Rewrite(kept)
    }
}

// earlier versions kept a second copy of each FTP and SFTP destination login that nothing read
pub fn retire_saved_credentials(app: tauri::AppHandle) {
    std::thread::spawn(move || {
        let state = app.state::<AppState>();
        let list = match state.config.lock() {
            Ok(config) => match config.get_user_config().get(RETIRED_LIST_KEY) {
                Some(list) => list.clone(),
                None => return,
            },
            Err(_) => return,
        };
        let mut pending = retired_keychain_ids(Some(&list));
        if state.vault.enabled() {
            pending = remove_from_keychain(pending, |id| state.vault.remove(id));
        }
        let saved = state
            .config
            .lock()
            .map_err(|_| "configuration lock poisoned".to_string())
            .and_then(|mut config| match leftover(&list, &pending) {
                Leftover::Nothing => config.remove_user_config_key(RETIRED_LIST_KEY).map(drop),
                Leftover::Rewrite(kept) => {
                    let entry = Map::from_iter([(RETIRED_LIST_KEY.to_string(), kept)]);
                    config.set_user_config_map(&entry)
                }
                Leftover::AsIs => Ok(()),
            });
        if let Err(error) = saved {
            tracing::warn!("Could not clean up the retired saved-credentials list: {error}");
        }
    });
}

#[cfg(test)]
mod tests {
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

    #[test]
    fn what_is_kept_for_a_later_try_holds_no_password() {
        let list = json!([
            {"id": "a", "vaulted": true, "ftpUser": "u"},
            {"id": "b", "vaulted": false, "ftpPasswd": "inline"},
        ]);
        let kept = keychain_only(&retired_keychain_ids(Some(&list)));
        assert_eq!(kept, json!([{"id": "a", "vaulted": true}]));
        assert_eq!(keychain_only(&retired_keychain_ids(Some(&kept))), kept);

        assert_eq!(leftover(&list, &[]), Leftover::Nothing);
        assert_eq!(
            leftover(&list, &["a".to_string()]),
            Leftover::Rewrite(kept.clone())
        );
        assert_eq!(leftover(&kept, &["a".to_string()]), Leftover::AsIs);
    }

    #[test]
    fn a_keychain_failure_keeps_that_entry_and_the_ones_after_it() {
        let ids = || vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let mut asked = Vec::new();
        let left = remove_from_keychain(ids(), |id| {
            asked.push(id.to_string());
            if id == "b" {
                Err("locked".to_string())
            } else {
                Ok(())
            }
        });
        assert_eq!(left, ["b", "c"]);
        assert_eq!(asked, ["a", "b"]);
        assert!(remove_from_keychain(ids(), |_| Ok(())).is_empty());
    }
}
