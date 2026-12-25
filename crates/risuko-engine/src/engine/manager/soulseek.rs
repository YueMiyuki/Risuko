use super::*;

impl TaskManager {
    async fn check_slsk_target_dir(
        &self,
        dir: &str,
        base: &str,
        options: &Map<String, Value>,
    ) -> Result<(), String> {
        let base_root = vec![PathBuf::from(base)];
        crate::engine::rpc_paths::check_save_dir(dir, &base_root)?;
        if options
            .get("risuko-rpc-untrusted")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let current = self.options.read().await.clone();
            let roots = crate::engine::rpc_paths::allowed_roots(&current);
            crate::engine::rpc_paths::check_save_dir(dir, &roots)?;
        }
        Ok(())
    }

    async fn slsk_base_dir(&self, options: &Map<String, Value>, hint: &str) -> String {
        let configured = self.options.read().await.slsk_download_dir();
        match configured {
            Some(dir) if !options.contains_key("dir") => dir,
            Some(_) | None => self.resolve_routing_for_task(options, hint).await.0,
        }
    }

    pub(super) async fn slsk_single_file_dir(
        &self,
        uri: &str,
        out_hint: &str,
        options: &Map<String, Value>,
    ) -> Result<Option<String>, String> {
        if options.contains_key("dir") {
            return Ok(None);
        }
        let (configured, parent) = {
            let global = self.options.read().await;
            (global.slsk_download_dir(), global.slsk_parent_folder())
        };
        if configured.is_none() && !parent {
            return Ok(None);
        }
        let base = match configured {
            Some(dir) => dir,
            None => self.resolve_routing_for_task(options, out_hint).await.0,
        };
        let target = crate::engine::slsk::single_file_dir(&base, uri, parent);
        self.check_slsk_target_dir(&target, &base, options).await?;
        Ok(Some(target))
    }

    pub async fn slsk_status(&self) -> Value {
        let options = self.options.read().await.clone();
        self.slsk.status(&options).await
    }

    pub async fn slsk_search(
        &self,
        query: &str,
        wait: std::time::Duration,
        limit: usize,
    ) -> Result<Value, String> {
        self.slsk.search(query, wait, limit).await
    }

    pub async fn slsk_browse(&self, user: &str) -> Result<Value, String> {
        self.slsk.browse(user).await
    }

    pub async fn slsk_browse_dirs(
        &self,
        user: &str,
        request: u64,
    ) -> Result<Vec<crate::engine::slsk::RemoteDir>, String> {
        self.slsk.browse_dirs(user, request).await
    }

    pub fn slsk_browse_stage(&self, user: &str) -> Option<crate::engine::slsk::BrowseStage> {
        self.slsk.browse_stage(user)
    }

    pub fn slsk_cancel_browse(&self, user: &str, request: u64) {
        self.slsk.cancel_browse(user, request);
    }

    pub async fn slsk_disconnect(&self) {
        self.slsk.shutdown().await;
    }

    pub async fn slsk_apply(&self) {
        self.slsk.apply().await;
    }

    pub async fn slsk_sign_in_to_share(&self) {
        self.slsk.sign_in_to_share().await;
    }

    pub async fn slsk_search_start(&self, query: &str) -> Result<u64, String> {
        self.slsk.start_search(query).await
    }

    pub fn slsk_search_poll(&self, id: u64, cursor: usize) -> Result<Value, String> {
        self.slsk.poll_search(id, cursor)
    }

    pub fn slsk_search_stop(&self, id: u64, remove: bool) -> bool {
        self.slsk.stop_search(id, remove)
    }

    pub async fn slsk_download_files(
        &self,
        user: &str,
        files: Vec<(String, u64)>,
        folder: Option<&str>,
        mut options: Map<String, Value>,
    ) -> Result<Vec<String>, String> {
        const MAX_SLSK_BATCH: usize = 5000;
        if files.is_empty() {
            return Err("Select at least one file".to_string());
        }
        if files.len() > MAX_SLSK_BATCH {
            return Err(format!(
                "Too many files in one request (max {MAX_SLSK_BATCH})"
            ));
        }
        let remote: Vec<risuko_slsk::RemoteFile> = files
            .into_iter()
            .map(|(path, size)| risuko_slsk::RemoteFile {
                path,
                size,
                attributes: Vec::new(),
            })
            .collect();
        let (plan, base): (Vec<(String, Option<String>)>, Option<String>) = match folder {
            Some(folder) => {
                let hint = remote
                    .first()
                    .map(|file| file.name())
                    .unwrap_or_else(|| strip_part_suffix(folder));
                let base = self.slsk_base_dir(&options, hint).await;
                let items = crate::engine::slsk::folder_download_plan(user, folder, &remote, &base)
                    .into_iter()
                    .map(|(uri, dir, _)| (uri, Some(dir)))
                    .collect();
                (items, Some(base))
            }
            None => (
                remote
                    .iter()
                    .map(|file| {
                        let target = risuko_slsk::SlskTarget {
                            username: user.to_string(),
                            path: file.path.clone(),
                            size: Some(file.size),
                        };
                        (target.to_uri(), None)
                    })
                    .collect(),
                None,
            ),
        };
        if plan.is_empty() {
            return Err("No files match the folder".to_string());
        }
        if plan.len() > 1 || folder.is_some() {
            options.remove("out");
        }
        for (uri, dir) in &plan {
            crate::engine::slsk::parse_slsk_uri(uri).map_err(|error| error.to_string())?;
            if let (Some(dir), Some(base)) = (dir.as_deref(), base.as_deref()) {
                self.check_slsk_target_dir(dir, base, &options).await?;
            }
        }
        let mut gids = Vec::with_capacity(plan.len());
        for (uri, dir) in plan {
            let mut per_file = options.clone();
            if let Some(dir) = dir {
                per_file.insert("dir".into(), Value::String(dir));
            }
            gids.push(
                self.add_legacy_p2p_task(TaskKind::Slsk, &uri, per_file)
                    .await?,
            );
        }
        Ok(gids)
    }

    pub async fn slsk_cancel_upload(&self, user: &str, path: &str) -> bool {
        self.slsk.cancel_upload(user, path).await
    }

    pub async fn slsk_download_folder(
        &self,
        user: &str,
        folder: &str,
        mut options: Map<String, Value>,
    ) -> Result<Vec<String>, String> {
        const MAX_SLSK_BATCH: usize = 5000;
        let files = self.slsk.folder_with_fallback(user, folder).await?;
        let hint = files
            .first()
            .map(|file| file.name())
            .unwrap_or_else(|| strip_part_suffix(folder));
        let base = self.slsk_base_dir(&options, hint).await;
        let plan = crate::engine::slsk::folder_download_plan(user, folder, &files, &base);
        if plan.is_empty() {
            return Err("The folder has no files".to_string());
        }
        if plan.len() > MAX_SLSK_BATCH {
            return Err(format!(
                "The folder has too many files (max {MAX_SLSK_BATCH})"
            ));
        }
        options.remove("out");
        for (uri, dir, _) in &plan {
            crate::engine::slsk::parse_slsk_uri(uri).map_err(|error| error.to_string())?;
            self.check_slsk_target_dir(dir, &base, &options).await?;
        }
        let mut gids = Vec::with_capacity(plan.len());
        for (uri, dir, _) in plan {
            let mut per_file = options.clone();
            per_file.insert("dir".into(), Value::String(dir));
            gids.push(
                self.add_legacy_p2p_task(TaskKind::Slsk, &uri, per_file)
                    .await?,
            );
        }
        Ok(gids)
    }

    pub async fn is_slsk_task(&self, gid: &str) -> bool {
        let tasks = self.tasks.read().await;
        self.tasks
            .find_task(&tasks, gid)
            .is_some_and(|task| task.kind == TaskKind::Slsk)
    }
}

#[cfg(test)]
mod tests;
