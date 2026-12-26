use std::sync::Arc;

use serde_json::json;

use super::RisukoCore;
use crate::preferences::{
    record_history_directory, remove_history_directory, MAX_HISTORY_DIRECTORIES,
};

impl RisukoCore {
    pub async fn record_history_directory(self: &Arc<Self>, dir: &str) -> Result<(), String> {
        let dir = dir.trim();
        let _turn = self.folder_lists.lock().await;
        let favorites = self.string_list_user_pref("favorite-directories");
        if dir.is_empty() || favorites.iter().any(|d| d == dir) {
            return Ok(());
        }
        let mut history = self.string_list_user_pref("history-directories");
        let before = history.clone();
        record_history_directory(&mut history, dir);
        if history == before {
            return Ok(());
        }
        self.save_preference(json!({ "history-directories": history }), false)
            .await?;
        Ok(())
    }

    pub async fn remove_history_directory(self: &Arc<Self>, dir: &str) -> Result<(), String> {
        let _turn = self.folder_lists.lock().await;
        let mut history = self.string_list_user_pref("history-directories");
        let mut favorites = self.string_list_user_pref("favorite-directories");
        remove_history_directory(&mut history, dir);
        remove_history_directory(&mut favorites, dir);
        self.save_folders(history, favorites).await
    }

    pub async fn toggle_favorite_directory(self: &Arc<Self>, dir: &str) -> Result<bool, String> {
        let dir = dir.trim();
        if dir.is_empty() {
            return Ok(false);
        }
        let _turn = self.folder_lists.lock().await;
        let mut history = self.string_list_user_pref("history-directories");
        let mut favorites = self.string_list_user_pref("favorite-directories");
        let was_added = match favorites.iter().position(|d| d == dir) {
            Some(at) => {
                favorites.remove(at);
                record_history_directory(&mut history, dir);
                false
            }
            None if favorites.len() >= MAX_HISTORY_DIRECTORIES => return Ok(false),
            None => {
                favorites.insert(0, dir.to_string());
                remove_history_directory(&mut history, dir);
                true
            }
        };
        self.save_folders(history, favorites).await?;
        Ok(was_added)
    }

    async fn save_folders(
        self: &Arc<Self>,
        history: Vec<String>,
        favorites: Vec<String>,
    ) -> Result<(), String> {
        let patch = json!({
            "history-directories": history,
            "favorite-directories": favorites,
        });
        self.save_preference(patch, false).await?;
        Ok(())
    }
}
