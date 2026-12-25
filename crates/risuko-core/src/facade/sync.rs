use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use risuko_engine::config::ConfigManager;
use risuko_engine::engine::options::json_bool;
use serde_json::{json, Map, Value};

use super::RisukoCore;
use crate::cloud_auth::{AuthStateSnapshot, LinkLoginOutcome, ServerAuthConfig, SyncUser};
use crate::cloud_sync::{
    keep_local_sync_secrets, merge_usenet_category_for_apply, pick_declared_keys,
    plan_category_sync, profile_dirty_key, push_retry_delay_ms, remote_needs_scrub,
    sanitize_incoming_category, shared_stats, without_sync_secrets, SyncReport, SyncSide, SyncStep,
    PUSH_DELAY_MS, STATS_CATEGORY, USENET_PROFILES_KEY,
};
use crate::config_keys::{all_sync_category_ids, categories_for_key, SYNC_REGISTRY};
use crate::runtime_policies::{CoreEvent, RuntimePolicies};

impl RisukoCore {
    pub fn auth_snapshot(&self) -> AuthStateSnapshot {
        self.auth.snapshot()
    }

    pub async fn fetch_server_config(&self) -> Result<ServerAuthConfig, String> {
        self.auth.fetch_server_config().await
    }

    pub async fn request_otp(&self, email: &str) -> Result<bool, String> {
        let locale = self.i18n().locale().to_string();
        self.auth.request_otp(email, &locale).await
    }

    pub async fn verify_otp(self: &Arc<Self>, email: &str, code: &str) -> Result<SyncUser, String> {
        let (token, user) = self.auth.verify_otp(email, code).await?;
        self.save_preference(json!({ "cloud-sync-token": token }), true)
            .await?;
        self.policies.emit(CoreEvent::AuthChanged);
        Ok(user)
    }

    pub fn github_oauth_url(&self) -> String {
        self.auth.github_oauth_url()
    }

    pub async fn complete_github_login(self: &Arc<Self>, code: &str) -> LinkLoginOutcome {
        let (outcome, token) = self.auth.complete_github_login(code).await;
        if let Some(tok) = token {
            let _ = self
                .save_preference(json!({ "cloud-sync-token": tok }), true)
                .await;
            self.policies.emit(CoreEvent::AuthChanged);
        }
        outcome
    }

    pub async fn logout(self: &Arc<Self>) -> Result<(), String> {
        self.reset_sync_state();
        self.auth.logout().await;
        self.save_preference(
            json!({
                "cloud-sync-token": Value::Null,
                "cloud-sync-category-timestamps": {},
                "cloud-sync-category-revs": {},
                "cloud-sync-dirty-keys": {},
                "cloud-sync-last-at": 0,
            }),
            true,
        )
        .await?;
        self.policies.emit(CoreEvent::AuthChanged);
        Ok(())
    }

    pub(super) fn reset_sync_state(&self) {
        self.sync_generation.fetch_add(1, Ordering::SeqCst);
        self.sync_http.reset_stats_pacing();
        if let Ok(mut pending) = self.auto_sync_pending.lock() {
            pending.clear();
        }
        if let Ok(mut handle) = self.auto_sync_handle.lock() {
            if let Some(h) = handle.take() {
                h.abort();
            }
        }
        self.auto_sync_attempt.store(0, Ordering::Relaxed);
        if let Ok(mut m) = self.scrubbed_revs.lock() {
            m.clear();
        }
        if let Ok(mut s) = self.purged_retired.lock() {
            s.clear();
        }
    }

    pub(super) fn is_cloud_sync_auto_pref(&self) -> bool {
        self.config
            .lock()
            .ok()
            .and_then(|c| {
                c.get_user_config()
                    .get("cloud-sync-auto")
                    .and_then(json_bool)
            })
            .unwrap_or(false)
    }

    pub fn is_auto_sync_enabled(&self) -> bool {
        self.is_cloud_sync_auto_pref() && self.auth.token().is_some()
    }

    pub(super) fn mark_stats_changed_for_sync(self: &Arc<Self>) {
        if !self.is_auto_sync_enabled() {
            return;
        }
        if !self
            .selected_sync_categories()
            .iter()
            .any(|c| c == STATS_CATEGORY)
        {
            return;
        }
        if let Ok(mut cfg) = self.config.lock() {
            let mut timestamps =
                parse_u64_map(cfg.get_user_config().get("cloud-sync-category-timestamps"));
            let now_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            timestamps.insert(STATS_CATEGORY.to_string(), now_secs);
            let mut updates = Map::new();
            updates.insert(
                "cloud-sync-category-timestamps".into(),
                serde_json::to_value(timestamps).unwrap_or(json!({})),
            );
            let _ = cfg.set_user_config_map(&updates);
        }
        self.queue_auto_sync_category(STATS_CATEGORY.to_string());
    }

    pub(super) fn schedule_auto_sync_for_keys(self: &Arc<Self>, keys: &[String]) {
        if !self.is_auto_sync_enabled() {
            return;
        }
        let selected = self.selected_sync_categories();
        for key in keys {
            for cat in categories_for_key(key) {
                if selected.iter().any(|s| s == &cat) {
                    self.queue_auto_sync_category(cat);
                }
            }
        }
    }

    fn queue_auto_sync_category(self: &Arc<Self>, category_id: String) {
        if let Ok(mut pending) = self.auto_sync_pending.lock() {
            pending.insert(category_id);
        }
        self.schedule_auto_sync_push(PUSH_DELAY_MS);
    }

    fn schedule_auto_sync_push(self: &Arc<Self>, mut delay_ms: u64) {
        let only_stats = self
            .auto_sync_pending
            .lock()
            .is_ok_and(|pending| pending.iter().all(|id| id == STATS_CATEGORY));
        if only_stats {
            delay_ms = delay_ms.max(self.sync_http.stats_push_wait().as_millis() as u64 + 1);
        }
        let this = Arc::clone(self);
        let handle = self.runtime().spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            if let Ok(mut guard) = this.auto_sync_handle.lock() {
                *guard = None;
            }
            if !this.is_auto_sync_enabled() {
                if let Ok(mut p) = this.auto_sync_pending.lock() {
                    p.clear();
                }
                this.auto_sync_attempt.store(0, Ordering::Relaxed);
                return;
            }
            let generation = this.sync_generation.load(Ordering::SeqCst);
            let hold_stats = !this.sync_http.stats_push_wait().is_zero();
            let categories: Vec<String> = this
                .auto_sync_pending
                .lock()
                .map(|mut pending| {
                    let mut due = std::mem::take(&mut *pending);
                    if hold_stats {
                        pending.extend(due.take(STATS_CATEGORY));
                    }
                    due.into_iter().collect()
                })
                .unwrap_or_default();
            if categories.is_empty() {
                this.push_what_is_still_pending();
                return;
            }
            let mut failed_retry = Vec::new();
            let mut sent = false;
            let active_token = this.auth.token();
            for cat_id in categories {
                if this.sync_generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                match this.push_single_category(&cat_id, generation).await {
                    Ok(done) => sent |= done,
                    Err(err) => {
                        tracing::warn!("[sync] auto push {cat_id} failed: {err}");
                        this.reconcile_auth_expiry(active_token.as_deref());
                        if this.auth.token().is_some() {
                            failed_retry.push(cat_id);
                        }
                    }
                }
            }
            if this.sync_generation.load(Ordering::SeqCst) != generation {
                return;
            }
            if !failed_retry.is_empty() {
                if let Ok(mut pending) = this.auto_sync_pending.lock() {
                    for cat in failed_retry {
                        pending.insert(cat);
                    }
                }
                let attempt = this.auto_sync_attempt.fetch_add(1, Ordering::Relaxed) + 1;
                this.schedule_auto_sync_push(push_retry_delay_ms(attempt));
                return;
            }
            this.auto_sync_attempt.store(0, Ordering::Relaxed);
            this.push_what_is_still_pending();
            if !sent {
                return;
            }
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            if let Ok(mut cfg) = this.config.lock() {
                let mut m = Map::new();
                m.insert("cloud-sync-last-at".into(), Value::from(now_ms));
                let _ = cfg.set_user_config_map(&m);
            }
        });
        if let Ok(mut guard) = self.auto_sync_handle.lock() {
            if let Some(prev) = guard.replace(handle) {
                prev.abort();
            }
        }
    }

    fn push_what_is_still_pending(self: &Arc<Self>) {
        let is_done = self
            .auto_sync_pending
            .lock()
            .is_ok_and(|pending| pending.is_empty());
        if !is_done {
            self.schedule_auto_sync_push(PUSH_DELAY_MS);
        }
    }

    async fn push_single_category(
        self: &Arc<Self>,
        cat_id: &str,
        generation: u64,
    ) -> Result<bool, String> {
        if self.sync_generation.load(Ordering::SeqCst) != generation {
            return Err("Sync was reset".to_string());
        }
        if cat_id == STATS_CATEGORY {
            // Flushing here would record stats and queue this push again
            let (local_rev, synced_dirty) = self.read_category_sync_meta(STATS_CATEGORY)?;
            let base_rev = local_rev.unwrap_or(0);
            let Some((ts, rev)) = self
                .sync_http
                .push_stats(&self.auth, &self.stats, base_rev)
                .await?
            else {
                return Ok(false);
            };
            if self.sync_generation.load(Ordering::SeqCst) != generation {
                return Err("Sync was reset".to_string());
            }
            self.persist_category_sync_meta(STATS_CATEGORY, Some(ts), Some(rev), &synced_dirty)?;
            return Ok(true);
        }
        let (local_rev, dirty_vec, local_data) = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            let u = cfg.get_user_config();
            let rv = parse_u64_map(u.get("cloud-sync-category-revs"))
                .get(cat_id)
                .copied();
            let dk = parse_string_vec_map(u.get("cloud-sync-dirty-keys"))
                .get(cat_id)
                .cloned();
            let merged_cfg = cfg
                .get_merged_config()
                .as_object()
                .cloned()
                .unwrap_or_default();
            (rv, dk, pick_declared_keys(cat_id, &merged_cfg))
        };
        if local_data.is_empty() {
            return Ok(true);
        }
        let dirty_slice = dirty_vec.as_deref();
        let synced_dirty = dirty_slice.unwrap_or(&[]);
        let (ts, rev, merged_data) = self
            .sync_http
            .push_category(
                &self.auth,
                cat_id,
                without_sync_secrets(cat_id, &local_data),
                dirty_slice,
                local_rev.unwrap_or(0),
            )
            .await?;
        if self.sync_generation.load(Ordering::SeqCst) != generation {
            return Err("Sync was reset".to_string());
        }
        if let Some(merged_conflict) = merged_data {
            self.apply_synced_category(cat_id, &local_data, &merged_conflict, dirty_slice)
                .await?;
        }
        self.persist_category_sync_meta(cat_id, Some(ts), Some(rev), synced_dirty)?;
        Ok(true)
    }

    pub async fn sync_on_startup(self: &Arc<Self>) -> Result<(), String> {
        if !self.is_auto_sync_enabled() {
            return Ok(());
        }
        if let Err(err) = self.sync_now(false).await {
            tracing::warn!("[sync] sync_on_startup failed: {err}");
            return Err(err);
        }
        Ok(())
    }

    pub async fn sync_now(self: &Arc<Self>, force_restore: bool) -> Result<SyncReport, String> {
        if self.sync_in_progress.swap(true, Ordering::SeqCst) {
            return Err("Sync already in progress".to_string());
        }
        struct SyncGuard<'a>(&'a AtomicBool);
        impl Drop for SyncGuard<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _guard = SyncGuard(&self.sync_in_progress);
        let generation = self.sync_generation.load(Ordering::SeqCst);
        let assert_gen = || {
            if self.sync_generation.load(Ordering::SeqCst) != generation {
                Err("Sync was reset".to_string())
            } else {
                Ok(())
            }
        };

        let active_token = self.auth.token();
        let remote = match self.sync_http.fetch_remote(&self.auth).await {
            Ok(r) => r,
            Err(e) => {
                self.reconcile_auth_expiry(active_token.as_deref());
                return Err(e);
            }
        };
        assert_gen()?;
        let selected = self.selected_sync_categories();
        let mut pushed = Vec::new();
        let mut pulled = Vec::new();
        let mut merged = Vec::new();
        let mut to_scrub: Vec<(String, u64)> = Vec::new();
        let mut stats_error = None;

        for cat_id in selected {
            assert_gen()?;
            if cat_id == STATS_CATEGORY {
                self.policies.flush_stats().await;
                let remote_raw = remote
                    .settings
                    .get(STATS_CATEGORY)
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                let remote_has_data = stats_has_data(&remote_raw);
                let (local_rev, synced_dirty) = self.read_category_sync_meta(STATS_CATEGORY)?;

                if force_restore {
                    if remote_has_data {
                        assert_gen()?;
                        if let Err(e) = self.stats.merge(Value::Object(remote_raw)).await {
                            stats_error = Some(e);
                            continue;
                        }
                        assert_gen()?;
                        self.persist_category_sync_meta(
                            STATS_CATEGORY,
                            remote.timestamps.get(STATS_CATEGORY).copied(),
                            remote.revs.get(STATS_CATEGORY).copied(),
                            &synced_dirty,
                        )?;
                        pulled.push(cat_id);
                    }
                    continue;
                }

                let mut changed = false;
                if remote_has_data {
                    assert_gen()?;
                    match self.stats.merge(Value::Object(remote_raw.clone())).await {
                        Ok(merged_changes) => changed = merged_changes,
                        Err(e) => {
                            stats_error = Some(e);
                            continue;
                        }
                    }
                }
                let shared = self
                    .stats
                    .with_store(|store| serde_json::to_value(shared_stats(store).ok()??).ok())
                    .await;
                let differs_from_remote = match &shared {
                    Some(Value::Object(shared)) => {
                        stats_has_data(shared) && (!remote_has_data || *shared != remote_raw)
                    }
                    _ => true,
                };

                let mut sent = None;
                if differs_from_remote {
                    assert_gen()?;
                    let base_rev = remote
                        .revs
                        .get(STATS_CATEGORY)
                        .copied()
                        .or(local_rev)
                        .unwrap_or(0);
                    match self
                        .sync_http
                        .push_stats(&self.auth, &self.stats, base_rev)
                        .await
                    {
                        Ok(Some(res)) => sent = Some(res),
                        Ok(None) => stats_error = Some("Payload too large".to_string()),
                        Err(e) => {
                            self.reconcile_auth_expiry(active_token.as_deref());
                            if self.auth.token().is_none() {
                                return Err(e);
                            }
                            stats_error = Some(e);
                        }
                    }
                }

                if let Some((ts, rev)) = sent {
                    assert_gen()?;
                    self.persist_category_sync_meta(
                        STATS_CATEGORY,
                        Some(ts),
                        Some(rev),
                        &synced_dirty,
                    )?;
                    if remote_has_data {
                        merged.push(cat_id);
                    } else {
                        pushed.push(cat_id);
                    }
                } else if remote_has_data
                    && (changed || remote.revs.get(STATS_CATEGORY).copied() != local_rev)
                {
                    assert_gen()?;
                    self.persist_category_sync_meta(
                        STATS_CATEGORY,
                        remote.timestamps.get(STATS_CATEGORY).copied(),
                        remote.revs.get(STATS_CATEGORY).copied(),
                        &synced_dirty,
                    )?;
                    pulled.push(cat_id);
                }
                continue;
            }

            let (local_ts, local_rev, dirty_vec, local_data) = {
                let cfg = self.config.lock().map_err(|e| e.to_string())?;
                let u = cfg.get_user_config();
                let ts = parse_u64_map(u.get("cloud-sync-category-timestamps"))
                    .get(&cat_id)
                    .copied();
                let rv = parse_u64_map(u.get("cloud-sync-category-revs"))
                    .get(&cat_id)
                    .copied();
                let dk = parse_string_vec_map(u.get("cloud-sync-dirty-keys"))
                    .get(&cat_id)
                    .cloned();
                let merged_cfg = cfg
                    .get_merged_config()
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                (ts, rv, dk, pick_declared_keys(&cat_id, &merged_cfg))
            };
            let dirty_slice = dirty_vec.as_deref();
            let synced_dirty = dirty_slice.unwrap_or(&[]);

            let remote_raw = remote
                .settings
                .get(&cat_id)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let remote_declared = sanitize_incoming_category(&cat_id, &remote_raw);
            let remote_rev = remote.revs.get(&cat_id).copied().unwrap_or(0);
            let already_scrubbed = self
                .scrubbed_revs
                .lock()
                .ok()
                .and_then(|m| m.get(&cat_id).copied())
                == Some(remote_rev);
            let needs_scrub = !remote_raw.is_empty()
                && !already_scrubbed
                && remote_needs_scrub(&cat_id, &remote_raw);

            let step = if force_restore {
                if !remote_declared.is_empty() {
                    SyncStep::Pull
                } else {
                    SyncStep::Skip
                }
            } else {
                plan_category_sync(
                    SyncSide {
                        has_data: !local_data.is_empty(),
                        timestamp: local_ts,
                        rev: local_rev,
                    },
                    SyncSide {
                        has_data: !remote_declared.is_empty(),
                        timestamp: remote.timestamps.get(&cat_id).copied(),
                        rev: remote.revs.get(&cat_id).copied(),
                    },
                    dirty_slice,
                )
            };

            if !force_restore && needs_scrub && matches!(step, SyncStep::Skip | SyncStep::Pull) {
                to_scrub.push((cat_id.clone(), remote_rev));
            }

            match step {
                SyncStep::Skip => {}
                SyncStep::Pull => {
                    assert_gen()?;
                    self.apply_synced_category(&cat_id, &local_data, &remote_declared, dirty_slice)
                        .await?;
                    assert_gen()?;
                    self.persist_category_sync_meta(
                        &cat_id,
                        remote.timestamps.get(&cat_id).copied(),
                        remote.revs.get(&cat_id).copied(),
                        synced_dirty,
                    )?;
                    pulled.push(cat_id);
                }
                SyncStep::Push => {
                    assert_gen()?;
                    let base_rev = remote_rev;
                    let (ts, rev, merged_data) = match self
                        .sync_http
                        .push_category(
                            &self.auth,
                            &cat_id,
                            without_sync_secrets(&cat_id, &local_data),
                            dirty_slice,
                            base_rev,
                        )
                        .await
                    {
                        Ok(res) => res,
                        Err(e) => {
                            self.reconcile_auth_expiry(active_token.as_deref());
                            return Err(e);
                        }
                    };
                    assert_gen()?;
                    if let Some(merged_conflict) = merged_data {
                        self.apply_synced_category(
                            &cat_id,
                            &local_data,
                            &merged_conflict,
                            dirty_slice,
                        )
                        .await?;
                    }
                    assert_gen()?;
                    self.persist_category_sync_meta(&cat_id, Some(ts), Some(rev), synced_dirty)?;
                    pushed.push(cat_id);
                }
                SyncStep::Merge => {
                    assert_gen()?;
                    let combined = crate::cloud_sync::merge_sync_conflict(
                        &cat_id,
                        &local_data,
                        &remote_declared,
                        dirty_slice,
                    );
                    self.apply_synced_category(&cat_id, &local_data, &combined, dirty_slice)
                        .await?;
                    assert_gen()?;
                    let base_rev = remote_rev;
                    let (ts, rev, merged_data) = match self
                        .sync_http
                        .push_category(
                            &self.auth,
                            &cat_id,
                            without_sync_secrets(&cat_id, &combined),
                            dirty_slice,
                            base_rev,
                        )
                        .await
                    {
                        Ok(res) => res,
                        Err(e) => {
                            self.reconcile_auth_expiry(active_token.as_deref());
                            return Err(e);
                        }
                    };
                    assert_gen()?;
                    if let Some(merged_conflict) = merged_data {
                        self.apply_synced_category(
                            &cat_id,
                            &local_data,
                            &merged_conflict,
                            dirty_slice,
                        )
                        .await?;
                    }
                    assert_gen()?;
                    self.persist_category_sync_meta(&cat_id, Some(ts), Some(rev), synced_dirty)?;
                    merged.push(cat_id);
                }
            }
        }

        if !force_restore {
            for (cat_id, _rev) in to_scrub {
                assert_gen()?;
                if self.push_single_category(&cat_id, generation).await.is_ok() {
                    if let Ok((Some(new_rev), _)) = self.read_category_sync_meta(&cat_id) {
                        if let Ok(mut map) = self.scrubbed_revs.lock() {
                            map.insert(cat_id, new_rev);
                        }
                    }
                }
            }

            for retired_id in &SYNC_REGISTRY.retired_sync_categories {
                let has_stale = remote
                    .settings
                    .get(retired_id)
                    .and_then(Value::as_object)
                    .is_some_and(|m| !m.is_empty());
                if !has_stale {
                    continue;
                }
                let newly_marked = self
                    .purged_retired
                    .lock()
                    .map(|mut s| s.insert(retired_id.clone()))
                    .unwrap_or(false);
                if !newly_marked {
                    continue;
                }
                assert_gen()?;
                let base_rev = remote.revs.get(retired_id).copied().unwrap_or(0);
                if let Err(err) = self
                    .sync_http
                    .purge_retired_category(&self.auth, retired_id, base_rev)
                    .await
                {
                    tracing::warn!("[sync] purge retired category {retired_id} failed: {err}");
                }
            }
        }

        assert_gen()?;
        if let Some(e) = stats_error {
            return Err(e);
        }
        let last_sync_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        {
            let mut cfg = self.config.lock().map_err(|e| e.to_string())?;
            let mut m = Map::new();
            m.insert("cloud-sync-last-at".into(), Value::from(last_sync_at));
            cfg.set_user_config_map(&m)?;
        }

        Ok(SyncReport {
            pushed,
            pulled,
            merged,
            last_sync_at,
        })
    }

    fn reconcile_auth_expiry(&self, expected_token: Option<&str>) {
        if let Some(tok) = expected_token {
            if self.auth.token().is_none() {
                clear_persisted_token_if_matches(&self.config, &self.policies, tok);
            }
        }
    }

    fn read_category_sync_meta(&self, cat_id: &str) -> Result<(Option<u64>, Vec<String>), String> {
        let cfg = self.config.lock().map_err(|e| e.to_string())?;
        let u = cfg.get_user_config();
        let rev = parse_u64_map(u.get("cloud-sync-category-revs"))
            .get(cat_id)
            .copied();
        let dirty = parse_string_vec_map(u.get("cloud-sync-dirty-keys"))
            .remove(cat_id)
            .unwrap_or_default();
        Ok((rev, dirty))
    }

    fn persist_category_sync_meta(
        &self,
        cat_id: &str,
        ts: Option<u64>,
        rev: Option<u64>,
        synced_dirty_keys: &[String],
    ) -> Result<(), String> {
        let mut cfg = self.config.lock().map_err(|e| e.to_string())?;
        let u = cfg.get_user_config();
        let mut timestamps = parse_u64_map(u.get("cloud-sync-category-timestamps"));
        let mut revs = parse_u64_map(u.get("cloud-sync-category-revs"));
        let mut dirty_map = parse_string_vec_map(u.get("cloud-sync-dirty-keys"));

        let entry = dirty_map.entry(cat_id.to_string()).or_default();
        entry.retain(|k| !synced_dirty_keys.iter().any(|sk| sk == k));
        let still_dirty = !entry.is_empty();

        if let Some(t) = ts {
            if still_dirty {
                let cur = timestamps.get(cat_id).copied().unwrap_or(0);
                timestamps.insert(cat_id.to_string(), cur.max(t));
            } else {
                timestamps.insert(cat_id.to_string(), t);
            }
        }
        if let Some(r) = rev {
            revs.insert(cat_id.to_string(), r);
        }

        let mut updates = Map::new();
        updates.insert(
            "cloud-sync-category-timestamps".into(),
            serde_json::to_value(timestamps).unwrap_or(json!({})),
        );
        updates.insert(
            "cloud-sync-category-revs".into(),
            serde_json::to_value(revs).unwrap_or(json!({})),
        );
        updates.insert(
            "cloud-sync-dirty-keys".into(),
            serde_json::to_value(dirty_map).unwrap_or(json!({})),
        );
        cfg.set_user_config_map(&updates)
    }

    async fn apply_synced_category(
        self: &Arc<Self>,
        cat_id: &str,
        local_data: &Map<String, Value>,
        incoming: &Map<String, Value>,
        dirty_keys: Option<&[String]>,
    ) -> Result<(), String> {
        if cat_id == STATS_CATEGORY {
            self.stats
                .merge(Value::Object(incoming.clone()))
                .await
                .map_err(|e| e.to_string())?;
            return Ok(());
        }
        let filtered = sanitize_incoming_category(cat_id, incoming);
        let mut to_save = if matches!(cat_id, "network" | "engine" | "tracker") {
            keep_local_sync_secrets(cat_id, local_data, &filtered)
        } else {
            filtered
        };
        if cat_id == "usenet" {
            to_save = merge_usenet_category_for_apply(local_data, &to_save, dirty_keys);
        }
        if to_save.is_empty() {
            return Ok(());
        }
        self.save_preference(Value::Object(to_save), true).await?;
        Ok(())
    }

    fn selected_sync_categories(&self) -> Vec<String> {
        let valid: std::collections::HashSet<String> =
            all_sync_category_ids().into_iter().collect();
        self.config
            .lock()
            .ok()
            .and_then(|c| {
                c.get_user_config()
                    .get("cloud-sync-categories")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .filter(|id| valid.contains(*id))
                            .map(str::to_string)
                            .collect::<Vec<_>>()
                    })
            })
            .unwrap_or_default()
    }
}

fn parse_u64_map(val: Option<&Value>) -> HashMap<String, u64> {
    let mut out = HashMap::new();
    if let Some(obj) = val.and_then(Value::as_object) {
        for (k, v) in obj {
            if let Some(n) = v.as_u64() {
                out.insert(k.clone(), n);
            }
        }
    }
    out
}

fn parse_string_vec_map(val: Option<&Value>) -> HashMap<String, Vec<String>> {
    let mut out = HashMap::new();
    if let Some(obj) = val.and_then(Value::as_object) {
        for (k, v) in obj {
            if let Some(arr) = v.as_array() {
                out.insert(
                    k.clone(),
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect(),
                );
            }
        }
    }
    out
}

pub(super) fn clear_persisted_token_if_matches(
    config: &Mutex<ConfigManager>,
    policies: &RuntimePolicies,
    expected_token: &str,
) {
    if let Ok(mut cfg) = config.lock() {
        let matches = cfg
            .get_user_config()
            .get("cloud-sync-token")
            .and_then(Value::as_str)
            == Some(expected_token);
        if matches {
            let mut m = Map::new();
            m.insert("cloud-sync-token".into(), Value::Null);
            let _ = cfg.set_user_config_map(&m);
        }
    }
    policies.emit(CoreEvent::AuthChanged);
}

fn stats_has_data(obj: &Map<String, Value>) -> bool {
    let non_empty = |key: &str| {
        obj.get(key)
            .and_then(Value::as_object)
            .is_some_and(|m| !m.is_empty())
    };
    non_empty("monthly") || non_empty("speed") || non_empty("baselines")
}

fn diff_usenet_profile_ids(prev: Option<&Value>, next: Option<&Value>) -> Vec<String> {
    fn collect(val: Option<&Value>) -> HashMap<&str, &Value> {
        let mut map = HashMap::new();
        if let Some(arr) = val.and_then(Value::as_array) {
            for item in arr {
                if let Some(id) = item
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    map.insert(id, item);
                }
            }
        }
        map
    }
    let prev_map = collect(prev);
    let next_map = collect(next);
    let mut ids = BTreeSet::new();
    for (id, next_val) in &next_map {
        if prev_map.get(id) != Some(next_val) {
            ids.insert((*id).to_string());
        }
    }
    for id in prev_map.keys() {
        if !next_map.contains_key(id) {
            ids.insert((*id).to_string());
        }
    }
    ids.into_iter().collect()
}

pub(super) fn mark_dirty_keys(
    user_updates: &mut Map<String, Value>,
    prev_user: &Map<String, Value>,
    system_updates: &Map<String, Value>,
) {
    let mut dirty = parse_string_vec_map(prev_user.get("cloud-sync-dirty-keys"));
    let mut timestamps = parse_u64_map(prev_user.get("cloud-sync-category-timestamps"));
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let mut changed = false;

    let keys: Vec<String> = user_updates
        .keys()
        .chain(system_updates.keys())
        .cloned()
        .collect();
    for key in &keys {
        if key == USENET_PROFILES_KEY {
            let changed_ids = diff_usenet_profile_ids(
                prev_user.get(USENET_PROFILES_KEY),
                user_updates.get(USENET_PROFILES_KEY),
            );
            for cat_id in categories_for_key(key) {
                if !changed_ids.is_empty() {
                    let entry = dirty.entry(cat_id.clone()).or_default();
                    for id in &changed_ids {
                        let pk = profile_dirty_key(id);
                        if !entry.iter().any(|k| k == &pk) {
                            entry.push(pk);
                        }
                    }
                    timestamps.insert(cat_id, now_secs);
                    changed = true;
                } else if prev_user.get(USENET_PROFILES_KEY)
                    != user_updates.get(USENET_PROFILES_KEY)
                {
                    let entry = dirty.entry(cat_id.clone()).or_default();
                    if !entry.iter().any(|k| k == key) {
                        entry.push(key.clone());
                    }
                    timestamps.insert(cat_id, now_secs);
                    changed = true;
                }
            }
            continue;
        }
        for cat_id in categories_for_key(key) {
            let entry = dirty.entry(cat_id.clone()).or_default();
            if !entry.iter().any(|k| k == key) {
                entry.push(key.clone());
            }
            timestamps.insert(cat_id, now_secs);
            changed = true;
        }
    }

    if changed {
        user_updates.insert(
            "cloud-sync-dirty-keys".into(),
            serde_json::to_value(dirty).unwrap_or(json!({})),
        );
        user_updates.insert(
            "cloud-sync-category-timestamps".into(),
            serde_json::to_value(timestamps).unwrap_or(json!({})),
        );
    }
}

#[cfg(test)]
mod tests;
