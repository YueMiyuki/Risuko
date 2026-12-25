use std::sync::atomic::Ordering;

use risuko_slsk::{flatten, BrowseStage, RemoteDir, RemoteFile};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::json::dirs_json;
use super::signin::STOPPING;
use super::SlskRuntime;

const MAX_BROWSE_CANCELS: usize = 256;

impl SlskRuntime {
    pub async fn browse(&self, user: &str) -> Result<Value, String> {
        let request = self.next_browse_id.fetch_add(1, Ordering::Relaxed);
        let dirs = self.browse_dirs(user, request).await?;
        Ok(dirs_json(user, &dirs))
    }

    fn browse_token(&self, user: &str, request: u64) -> CancellationToken {
        let key = (user.to_string(), request);
        let mut cancels = self.browse_cancels.lock();
        if cancels.len() >= MAX_BROWSE_CANCELS && !cancels.contains_key(&key) {
            cancels.retain(|_, token| !token.is_cancelled());
            if cancels.len() >= MAX_BROWSE_CANCELS {
                if let Some(oldest) = cancels.keys().min_by_key(|(_, id)| *id).cloned() {
                    cancels.remove(&oldest);
                }
            }
        }
        cancels.entry(key).or_default().clone()
    }

    pub async fn browse_dirs(&self, user: &str, request: u64) -> Result<Vec<RemoteDir>, String> {
        let cancel = self.browse_token(user, request);
        let browse = async {
            let session = self.session().await?;
            session
                .browse(user)
                .await
                .map_err(|error| error.to_string())
        };
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => Err("cancelled".to_string()),
            () = self.closed.cancelled() => Err(STOPPING.to_string()),
            result = browse => result,
        };
        self.browse_cancels
            .lock()
            .remove(&(user.to_string(), request));
        result
    }

    // The request may not have started yet, so the cancelled token waits for it
    pub fn cancel_browse(&self, user: &str, request: u64) {
        self.browse_token(user, request).cancel();
    }

    pub fn browse_stage(&self, user: &str) -> Option<BrowseStage> {
        self.live
            .try_lock()
            .ok()?
            .session
            .as_ref()?
            .browse_stage(user)
    }

    pub async fn folder_with_fallback(
        &self,
        user: &str,
        folder: &str,
    ) -> Result<Vec<RemoteFile>, String> {
        let folder = folder.trim_end_matches('\\');
        let session = self.session().await?;
        let direct = session
            .folder_contents(user, folder)
            .await
            .map(|dirs| flatten(&dirs))
            .map_err(|error| error.to_string());
        let prefix = format!("{folder}\\");
        if let Ok(files) = &direct {
            if files.iter().any(|file| file.path.starts_with(&prefix)) {
                return direct;
            }
        }
        let dirs = self
            .session()
            .await?
            .browse(user)
            .await
            .map_err(|error| match &direct {
                Err(first) => format!("{first}; browsing the shares failed too: {error}"),
                Ok(_) => error.to_string(),
            })?;
        Ok(within_folder(flatten(&dirs), folder))
    }
}

fn within_folder(files: Vec<RemoteFile>, folder: &str) -> Vec<RemoteFile> {
    let prefix = format!("{}\\", folder.trim_end_matches('\\'));
    files
        .into_iter()
        .filter(|file| file.path.starts_with(&prefix))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_requests_keep_only_files_below_the_folder() {
        let files = vec![
            file("Music\\Album\\01.mp3"),
            file("Music\\Album\\CD2\\02.mp3"),
            file("Music\\Album2\\03.mp3"),
            file("Music\\Album"),
        ];
        let kept = within_folder(files, "Music\\Album");
        let paths: Vec<_> = kept.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, ["Music\\Album\\01.mp3", "Music\\Album\\CD2\\02.mp3"]);
    }

    fn file(path: &str) -> RemoteFile {
        RemoteFile {
            path: path.into(),
            size: 1,
            attributes: Vec::new(),
        }
    }
}
