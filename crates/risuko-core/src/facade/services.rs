use std::path::PathBuf;

use risuko_engine::engine;
use risuko_engine::engine::stats::{DownloadStatsQuery, DownloadStatsView};
use risuko_engine::engine::upload::{UploadRule, UploadSinkRecord};
use risuko_engine::engine::usenet::{UsenetCredentials, UsenetProviderProfile};
use serde_json::{json, Map, Value};

use super::RisukoCore;
use crate::completion_script::{run_script, ScriptPair, ScriptRunResult};
use crate::cookie_ops::{self, CookieEntryView, ImportedCookies, RetryWithCookiesPayload};
use crate::health::{self, HealthPlatformContext, HealthReport};
use crate::logging::{self, LogFileSummary, LogReadResult};
use crate::runtime_policies::CoreEvent;
use crate::share_service::{ResolvedShareSession, ShareTransfer};
use crate::usenet_ops::{self};
use crate::{slsk_ops, slsk_view, upload_ops};

impl RisukoCore {
    pub async fn list_browsers(&self) -> Vec<crate::cookie_ops::BrowserInfo> {
        cookie_ops::available_browsers().await
    }

    pub async fn import_browser_cookies(
        &self,
        browser: &str,
        url: &str,
        persist: bool,
        user_agent: Option<String>,
    ) -> Result<ImportedCookies, String> {
        cookie_ops::import_browser_cookies(browser, url, persist, user_agent).await
    }

    pub async fn list_cookie_entries(&self) -> Result<Vec<CookieEntryView>, String> {
        cookie_ops::list_cookie_entries().await
    }

    pub async fn delete_cookie_entry(&self, host: &str) -> Result<bool, String> {
        cookie_ops::delete_cookie_entry(host).await
    }

    pub async fn clear_cookie_entries(&self) -> Result<(), String> {
        cookie_ops::clear_cookie_entries().await
    }

    pub async fn retry_with_cookies(
        &self,
        gid: &str,
        payload: RetryWithCookiesPayload,
    ) -> Result<(), String> {
        self.policies.mark_cloudflare_retried(gid);
        cookie_ops::retry_with_cookies(gid, payload).await
    }

    pub async fn capture_user_agent(&self) -> Result<String, String> {
        cookie_ops::capture_user_agent().await
    }

    pub fn skip_cloudflare_host(&self, host: &str) {
        self.policies.skip_cloudflare_host(host);
    }

    pub fn clear_cloudflare_retried(&self, gid: &str) {
        self.policies.clear_cloudflare_retried(gid);
    }

    pub async fn slsk_status(&self) -> Result<slsk_view::Status, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        slsk_view::decode(mgr.slsk_status().await)
    }

    pub async fn slsk_search(&self, query: &str) -> Result<Value, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.slsk_search(query, std::time::Duration::from_secs(8), 400)
            .await
    }

    pub async fn slsk_search_start(&self, query: &str) -> Result<u64, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.slsk_search_start(query).await
    }

    pub async fn slsk_search_poll(
        &self,
        id: u64,
        cursor: usize,
    ) -> Result<slsk_view::SearchPoll, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        slsk_view::decode(mgr.slsk_search_poll(id, cursor)?)
    }

    pub async fn slsk_search_stop(&self, id: u64, remove: bool) -> bool {
        match engine::get_manager().await {
            Some(mgr) => mgr.slsk_search_stop(id, remove),
            None => false,
        }
    }

    pub async fn slsk_download_files(
        &self,
        user: &str,
        files: Vec<(String, u64)>,
        folder: Option<&str>,
    ) -> Result<usize, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let gids = mgr
            .slsk_download_files(user, files, folder, Map::new())
            .await?;
        let _ = mgr.save_session().await;
        if !gids.is_empty() {
            self.policies.ensure_active_sampler(&self.runtime_handle());
        }
        Ok(gids.len())
    }

    pub async fn slsk_browse(
        &self,
        user: &str,
        request: u64,
    ) -> Result<Vec<engine::slsk::RemoteDir>, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.slsk_browse_dirs(user, request).await
    }

    pub async fn slsk_browse_stage(&self, user: &str) -> Option<engine::slsk::BrowseStage> {
        engine::get_manager().await?.slsk_browse_stage(user)
    }

    pub async fn slsk_cancel_browse(&self, user: &str, request: u64) {
        if let Some(mgr) = engine::get_manager().await {
            mgr.slsk_cancel_browse(user, request);
        }
    }

    pub async fn slsk_download(&self, user: &str, path: &str, size: u64) -> Result<String, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let uri = engine::slsk::SlskTarget {
            username: user.to_string(),
            path: path.to_string(),
            size: Some(size),
        }
        .to_uri();
        let gid = mgr
            .add_legacy_p2p_task(engine::task::TaskKind::Slsk, &uri, Map::new())
            .await?;
        let _ = mgr.save_session().await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        Ok(gid)
    }

    pub async fn slsk_download_folder(&self, user: &str, folder: &str) -> Result<usize, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let gids = mgr.slsk_download_folder(user, folder, Map::new()).await?;
        let _ = mgr.save_session().await;
        if !gids.is_empty() {
            self.policies.ensure_active_sampler(&self.runtime_handle());
        }
        Ok(gids.len())
    }

    pub async fn slsk_cancel_upload(&self, user: &str, path: &str) -> bool {
        match engine::get_manager().await {
            Some(mgr) => mgr.slsk_cancel_upload(user, path).await,
            None => false,
        }
    }

    pub async fn slsk_save_password(
        &self,
        password: &str,
    ) -> Result<slsk_ops::PasswordStore, String> {
        let config_dir = self.paths.config_dir.clone();
        let vault = self.vault.clone();
        let password = password.to_string();
        let saved = tokio::task::spawn_blocking(move || {
            slsk_ops::save_password(&config_dir, &vault, &password)
        })
        .await
        .map_err(|error| error.to_string())??;
        if let Some(mgr) = engine::get_manager().await {
            mgr.slsk_apply().await;
        }
        Ok(saved)
    }

    pub async fn slsk_forget_password(&self) -> Result<(), String> {
        let config_dir = self.paths.config_dir.clone();
        let vault = self.vault.clone();
        let cleared =
            tokio::task::spawn_blocking(move || slsk_ops::clear_password(&config_dir, &vault))
                .await
                .map_err(|error| error.to_string())
                .and_then(|res| res);
        if let Some(mgr) = engine::get_manager().await {
            mgr.slsk_disconnect().await;
        }
        cleared
    }

    pub fn slsk_clear_password(&self) -> Result<(), String> {
        slsk_ops::clear_password(&self.paths.config_dir, &self.vault)
    }

    pub fn slsk_has_password(&self) -> bool {
        slsk_ops::has_password(&self.paths.config_dir, &self.vault)
    }

    pub async fn slsk_has_password_async(&self) -> bool {
        let config_dir = self.paths.config_dir.clone();
        let vault = self.vault.clone();
        tokio::task::spawn_blocking(move || slsk_ops::has_password(&config_dir, &vault))
            .await
            .unwrap_or(false)
    }

    pub fn usenet_save_credentials(
        &self,
        profile_id: &str,
        username: Option<String>,
        password: Option<String>,
    ) -> Result<(), String> {
        usenet_ops::save_credentials(
            &self.paths.config_dir,
            &self.vault,
            profile_id,
            username,
            password,
        )
    }

    pub fn usenet_remove_credentials(&self, profile_id: &str) -> Result<(), String> {
        usenet_ops::remove_credentials(&self.paths.config_dir, &self.vault, profile_id)
    }

    pub fn usenet_has_credentials(&self, profile_id: &str) -> Result<bool, String> {
        usenet_ops::has_credentials(&self.paths.config_dir, &self.vault, profile_id)
    }

    pub async fn usenet_test_profile(
        &self,
        profile: UsenetProviderProfile,
        inline_credentials: Option<UsenetCredentials>,
    ) -> Result<String, String> {
        usenet_ops::test_profile(&self.config, &self.vault, profile, inline_credentials).await
    }

    pub async fn list_upload_sinks(&self) -> Vec<UploadSinkRecord> {
        self.upload_sinks.list_sinks().await
    }

    pub async fn add_upload_sink(
        &self,
        record: UploadSinkRecord,
        login_from: Option<String>,
    ) -> Result<UploadSinkRecord, String> {
        upload_ops::add_sink(&self.upload_sinks, &self.vault, record, login_from).await
    }

    pub async fn update_upload_sink(&self, record: UploadSinkRecord) -> Result<(), String> {
        upload_ops::update_sink(&self.upload_sinks, &self.vault, record).await
    }

    pub async fn remove_upload_sink(&self, id: &str) -> Result<(), String> {
        upload_ops::remove_sink(&self.upload_sinks, &self.vault, id).await
    }

    pub async fn test_upload_sink(&self, id: &str) -> Result<(), String> {
        self.upload_sinks.test_sink(id).await
    }

    pub async fn get_default_upload_sink(&self) -> Option<String> {
        self.upload_sinks.default_sink_id().await
    }

    pub async fn set_default_upload_sink(&self, id: Option<String>) -> Result<(), String> {
        self.upload_sinks.set_default_sink(id).await
    }

    pub async fn list_upload_rules(&self) -> Vec<UploadRule> {
        self.upload_sinks.list_rules().await
    }

    pub async fn add_upload_rule(&self, rule: UploadRule) -> Result<UploadRule, String> {
        upload_ops::add_rule(&self.upload_sinks, rule).await
    }

    pub async fn update_upload_rule(&self, rule: UploadRule) -> Result<(), String> {
        self.upload_sinks.update_rule(rule).await
    }

    pub async fn remove_upload_rule(&self, id: &str) -> Result<(), String> {
        self.upload_sinks.remove_rule(id).await
    }

    pub async fn list_upload_jobs(&self) -> Value {
        serde_json::to_value(self.upload_sinks.list_jobs().await).unwrap_or(json!([]))
    }

    pub async fn cancel_upload_job(&self, id: &str) -> Result<(), String> {
        self.upload_sinks.cancel_job(id).await
    }

    pub async fn clear_upload_history(&self) {
        self.upload_sinks.clear_history().await;
    }

    pub async fn get_download_stats(
        &self,
        query: DownloadStatsQuery,
    ) -> Result<DownloadStatsView, String> {
        self.policies.flush_stats().await;
        self.stats.query(query).await
    }

    pub async fn get_stats_timeline(
        &self,
        preset: crate::stats_timeline::StatsPreset,
    ) -> Result<crate::stats_timeline::StatsTimelineView, String> {
        self.policies.flush_stats().await;
        let now = chrono::Local::now();
        let query = crate::stats_timeline::query_for_preset_at(preset, now);
        let raw = self.stats.query(query).await?;
        Ok(crate::stats_timeline::build_stats_timeline_at(
            &raw, preset, now,
        ))
    }

    pub async fn run_health_checks(
        &self,
        categories: Option<&[String]>,
        slow_probes: bool,
        mut platform: HealthPlatformContext,
    ) -> Result<HealthReport, String> {
        let vault = self.vault.clone();
        platform.vault_enabled = tokio::task::spawn_blocking(move || vault.enabled())
            .await
            .unwrap_or(false);
        let (sys, usr) = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            (
                cfg.get_system_config().clone(),
                cfg.get_user_config().clone(),
            )
        };
        Ok(
            health::run_health_checks(&sys, &usr, &self.log_dir, categories, slow_probes, platform)
                .await,
        )
    }

    pub fn list_log_files(&self) -> Result<Vec<LogFileSummary>, String> {
        logging::list_log_files(&self.log_dir)
    }

    pub fn read_log_file(
        &self,
        name: &str,
        levels: Option<&[String]>,
        query: Option<&str>,
    ) -> Result<LogReadResult, String> {
        logging::read_log_file(&self.log_dir, name, levels, query)
    }

    pub fn share_list(&self) -> Vec<ShareTransfer> {
        self.share.list_transfers()
    }

    pub async fn share_start_send(&self, paths: Vec<PathBuf>) -> Result<ShareTransfer, String> {
        let announce = || self.policies.emit(CoreEvent::ShareUpdated);
        let res = self.share.start_send(&self.auth, paths, announce).await;
        self.policies.emit(CoreEvent::ShareUpdated);
        res
    }

    pub async fn share_lookup_code(&self, input: &str) -> Result<ResolvedShareSession, String> {
        self.share.resolve_by_code(&self.auth, input).await
    }

    pub async fn share_resolve_id(&self, share_id: &str) -> Result<ResolvedShareSession, String> {
        self.share.resolve_by_id(&self.auth, share_id).await
    }

    pub async fn share_start_receive(
        &self,
        session: ResolvedShareSession,
        dest_dir: PathBuf,
    ) -> Result<ShareTransfer, String> {
        let res = self
            .share
            .start_receive(&self.auth, session, dest_dir)
            .await;
        self.policies.emit(CoreEvent::ShareUpdated);
        res
    }

    pub async fn share_cancel(&self, id: &str) -> Result<(), String> {
        let res = self.share.cancel(&self.auth, id).await;
        self.policies.emit(CoreEvent::ShareUpdated);
        res
    }

    pub fn share_cancel_pending_receive(&self, share_id: &str) {
        self.share.cancel_pending_receive(share_id);
        self.policies.emit(CoreEvent::ShareUpdated);
    }

    pub fn share_remove(&self, id: &str) {
        self.share.cancel_in_runtime(self.runtime().handle(), id);
        self.share.remove_transfer(id);
        self.policies.emit(CoreEvent::ShareUpdated);
    }

    pub async fn is_completion_script_approved(&self, command: &str, args: &str) -> bool {
        let pair = ScriptPair::new(command, args);
        !pair.command.is_empty()
            && !pair.too_long()
            && self.approvals.is_approved_async(&pair).await
    }

    pub fn approve_completion_script(&self, command: &str, args: &str) -> Result<(), String> {
        self.approvals.approve(&ScriptPair::new(command, args))
    }

    pub async fn approve_and_run_completion_script(
        &self,
        command: &str,
        args: &str,
    ) -> Result<(), String> {
        let pair = ScriptPair::new(command, args);
        self.approvals.approve(&pair)?;
        self.policies.run_pending_scripts_for_pair(&pair).await;
        Ok(())
    }

    pub fn decline_completion_script(&self, command: &str, args: &str) {
        let pair = ScriptPair::new(command, args);
        self.approvals.decline(&pair);
        self.policies.discard_pending_scripts_for_pair(&pair);
    }

    pub async fn test_completion_script(
        &self,
        command: &str,
        args: &str,
        timeout_ms: Option<u64>,
    ) -> ScriptRunResult {
        let pair = ScriptPair::new(command, args);
        if pair.command.is_empty() {
            return ScriptRunResult {
                success: false,
                exit_code: None,
                stdout: String::new(),
                stderr: "command is empty".to_string(),
                duration_ms: 0,
                timed_out: false,
                message: Some("command is empty".to_string()),
            };
        }
        if pair.too_long() || !self.approvals.is_approved_async(&pair).await {
            return ScriptRunResult {
                success: false,
                exit_code: None,
                stdout: String::new(),
                stderr: "Completion script is not approved".to_string(),
                duration_ms: 0,
                timed_out: false,
                message: Some("Completion script is not approved".to_string()),
            };
        }
        run_script(
            &pair.command,
            &pair.args,
            "/tmp/risuko-test-file",
            "0000000000000000000000000000000000000000",
            "complete",
            timeout_ms,
        )
        .await
    }
}

#[cfg(test)]
mod tests;
