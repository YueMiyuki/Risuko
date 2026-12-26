use std::sync::Arc;

use serde_json::{Map, Value};

use super::local::LocalCategory;
use super::{lock, RisukoCore};
use crate::cloud_sync::{
    merge_sync_conflict, plan_category_sync, remote_needs_scrub, sanitize_incoming_category,
    shared_stats, RemoteSettings, SyncReport, SyncSide, SyncStep, STATS_CATEGORY,
};
use crate::config_keys::SYNC_REGISTRY;

#[derive(Default)]
struct Tally {
    pushed: Vec<String>,
    pulled: Vec<String>,
    merged: Vec<String>,
    to_scrub: Vec<String>,
    // Kept for the end, so that the other categories still get their turn
    stats_error: Option<String>,
}

#[derive(Clone, Copy)]
struct Pass {
    generation: u64,
    is_restore: bool,
}

fn has_stats(stats: &Map<String, Value>) -> bool {
    ["monthly", "speed", "baselines"].iter().any(|key| {
        stats
            .get(*key)
            .and_then(Value::as_object)
            .is_some_and(|entries| !entries.is_empty())
    })
}

impl RisukoCore {
    pub async fn sync_on_startup(self: &Arc<Self>) -> Result<(), String> {
        if !self.is_auto_sync_enabled() {
            return Ok(());
        }
        self.sync_now(false)
            .await
            .map(drop)
            .inspect_err(|err| tracing::warn!("[sync] sync_on_startup failed: {err}"))
    }

    pub async fn sync_now(self: &Arc<Self>, force_restore: bool) -> Result<SyncReport, String> {
        let Ok(_manual) = self.sync.manual.try_lock() else {
            return Err("Sync already in progress".to_string());
        };
        let _turn = self.sync.turn.lock().await;
        let pass = Pass {
            generation: self.sync.generation(),
            is_restore: force_restore,
        };
        let used_token = self.auth.token();
        let tally = self.run_pass(pass).await.inspect_err(|_| {
            self.reconcile_auth_expiry(used_token.as_deref());
        })?;
        self.sync.check(pass.generation)?;
        if let Some(err) = tally.stats_error {
            return Err(err);
        }
        let last_sync_at = risuko_util::now_ms();
        self.record_last_sync(last_sync_at, pass.generation)?;
        Ok(SyncReport {
            pushed: tally.pushed,
            pulled: tally.pulled,
            merged: tally.merged,
            last_sync_at,
        })
    }

    async fn run_pass(self: &Arc<Self>, pass: Pass) -> Result<Tally, String> {
        let remote = self.sync.server.fetch_remote(&self.auth).await?;
        let mut tally = Tally::default();
        for category in self.selected_sync_categories() {
            self.sync.check(pass.generation)?;
            if category != STATS_CATEGORY {
                self.sync_settings(pass, &remote, category, &mut tally)
                    .await?;
            } else if let Err(err) = self.sync_stats(pass, &remote, &mut tally).await {
                self.sync.check(pass.generation)?;
                if self.auth.token().is_none() {
                    return Err(err);
                }
                tally.stats_error = Some(err);
            }
        }
        if !pass.is_restore {
            self.scrub(pass, std::mem::take(&mut tally.to_scrub))
                .await?;
            self.purge_retired(pass, &remote).await?;
        }
        Ok(tally)
    }

    async fn sync_settings(
        self: &Arc<Self>,
        pass: Pass,
        remote: &RemoteSettings,
        category: String,
        tally: &mut Tally,
    ) -> Result<(), String> {
        let local = self.local_category(&category)?;
        let empty = Map::new();
        let raw = remote.settings.get(&category).and_then(Value::as_object);
        let raw = raw.unwrap_or(&empty);
        let theirs = sanitize_incoming_category(&category, raw);
        let remote_timestamp = remote.timestamps.get(&category).copied();
        let remote_rev = remote.revs.get(&category).copied();

        let step = if !pass.is_restore {
            plan_category_sync(
                SyncSide {
                    has_data: !local.data.is_empty(),
                    timestamp: local.timestamp,
                    rev: local.rev,
                },
                SyncSide {
                    has_data: !theirs.is_empty(),
                    timestamp: remote_timestamp,
                    rev: remote_rev,
                },
                local.dirty.as_deref(),
            )
        } else if theirs.is_empty() {
            SyncStep::Skip
        } else {
            SyncStep::Pull
        };

        // Push and merge replace what the server holds anyway
        if matches!(step, SyncStep::Skip | SyncStep::Pull) {
            let scrubbed = lock(&self.sync.once).scrubbed_revs.get(&category).copied();
            if scrubbed != Some(remote_rev.unwrap_or(0)) && remote_needs_scrub(&category, raw) {
                tally.to_scrub.push(category.clone());
            }
        }

        let base_rev = remote_rev.unwrap_or(0);
        let dirty = local.dirty.as_deref();
        match step {
            SyncStep::Skip => {}
            SyncStep::Pull => {
                self.apply_synced_category(&category, &local.data, &theirs, dirty, pass.generation)
                    .await?;
                self.persist_category_sync_meta(
                    &category,
                    remote_timestamp,
                    remote_rev,
                    dirty.unwrap_or_default(),
                    pass.generation,
                )?;
                tally.pulled.push(category);
            }
            SyncStep::Push => {
                self.push_settings(&category, &local, &local.data, base_rev, pass.generation)
                    .await?;
                tally.pushed.push(category);
            }
            SyncStep::Merge => {
                let combined = merge_sync_conflict(&category, &local.data, &theirs, dirty);
                self.apply_synced_category(
                    &category,
                    &local.data,
                    &combined,
                    dirty,
                    pass.generation,
                )
                .await?;
                self.sync.check(pass.generation)?;
                self.push_settings(&category, &local, &combined, base_rev, pass.generation)
                    .await?;
                tally.merged.push(category);
            }
        }
        Ok(())
    }

    async fn push_settings(
        self: &Arc<Self>,
        category: &str,
        local: &LocalCategory,
        outgoing: &Map<String, Value>,
        base_rev: u64,
        generation: u64,
    ) -> Result<(), String> {
        self.sync.check(generation)?;
        let dirty = local.dirty.as_deref();
        let (saved, instead) = self
            .sync
            .server
            .push_category(&self.auth, category, outgoing, dirty, base_rev)
            .await?;
        if let Some(instead) = instead {
            self.apply_synced_category(category, &local.data, &instead, dirty, generation)
                .await?;
        }
        self.persist_category_sync_meta(
            category,
            Some(saved.updated_at),
            Some(saved.rev),
            dirty.unwrap_or_default(),
            generation,
        )
    }

    // Says whether anything went out
    pub(super) async fn push_category_alone(
        self: &Arc<Self>,
        category: &str,
        generation: u64,
    ) -> Result<bool, String> {
        self.sync.check(generation)?;
        let local = self.local_category(category)?;
        if category != STATS_CATEGORY {
            if !local.data.is_empty() {
                let base_rev = local.rev.unwrap_or(0);
                self.push_settings(category, &local, &local.data, base_rev, generation)
                    .await?;
            }
            return Ok(true);
        }
        // Flushing the recorder here would queue this push again
        let base_rev = local.rev.unwrap_or(0);
        let server = &self.sync.server;
        let Some(saved) = server.push_stats(&self.auth, &self.stats, base_rev).await? else {
            return Ok(false);
        };
        self.persist_category_sync_meta(
            category,
            Some(saved.updated_at),
            Some(saved.rev),
            local.dirty.as_deref().unwrap_or_default(),
            generation,
        )?;
        Ok(true)
    }

    async fn sync_stats(
        &self,
        pass: Pass,
        remote: &RemoteSettings,
        tally: &mut Tally,
    ) -> Result<(), String> {
        self.policies.recorder.flush().await;
        let local = self.local_category(STATS_CATEGORY)?;
        let synced = local.dirty.as_deref().unwrap_or_default();
        let remote_timestamp = remote.timestamps.get(STATS_CATEGORY).copied();
        let remote_rev = remote.revs.get(STATS_CATEGORY).copied();
        let theirs = remote
            .settings
            .get(STATS_CATEGORY)
            .and_then(Value::as_object)
            .filter(|theirs| has_stats(theirs));

        let mut has_changed = false;
        if let Some(theirs) = theirs {
            self.sync.check(pass.generation)?;
            has_changed = self.stats.merge(Value::Object(theirs.clone())).await?;
            self.sync.check(pass.generation)?;
        }

        if !pass.is_restore {
            let ours = self
                .stats
                .with_store(|store| serde_json::to_value(shared_stats(store).ok()??).ok())
                .await;
            let differs = match (&ours, theirs) {
                (Some(Value::Object(ours)), theirs) => has_stats(ours) && theirs != Some(ours),
                _ => true,
            };
            if differs {
                self.sync.check(pass.generation)?;
                let base_rev = remote_rev.or(local.rev).unwrap_or(0);
                let server = &self.sync.server;
                match server.push_stats(&self.auth, &self.stats, base_rev).await? {
                    Some(saved) => {
                        self.persist_category_sync_meta(
                            STATS_CATEGORY,
                            Some(saved.updated_at),
                            Some(saved.rev),
                            synced,
                            pass.generation,
                        )?;
                        let into = if theirs.is_some() {
                            &mut tally.merged
                        } else {
                            &mut tally.pushed
                        };
                        into.push(STATS_CATEGORY.to_string());
                        return Ok(());
                    }
                    None => tally.stats_error = Some("Payload too large".to_string()),
                }
            }
        }

        let is_news = pass.is_restore || has_changed || remote_rev != local.rev;
        if theirs.is_some() && is_news {
            self.persist_category_sync_meta(
                STATS_CATEGORY,
                remote_timestamp,
                remote_rev,
                synced,
                pass.generation,
            )?;
            tally.pulled.push(STATS_CATEGORY.to_string());
        }
        Ok(())
    }

    // Takes back what an older version uploaded and this one would not
    async fn scrub(self: &Arc<Self>, pass: Pass, categories: Vec<String>) -> Result<(), String> {
        for category in categories {
            self.sync.check(pass.generation)?;
            if self
                .push_category_alone(&category, pass.generation)
                .await
                .is_ok()
            {
                if let Some(rev) = self.local_category(&category)?.rev {
                    lock(&self.sync.once).scrubbed_revs.insert(category, rev);
                }
            }
        }
        Ok(())
    }

    async fn purge_retired(&self, pass: Pass, remote: &RemoteSettings) -> Result<(), String> {
        for retired in &SYNC_REGISTRY.retired_sync_categories {
            let stored = remote.settings.get(retired).and_then(Value::as_object);
            let is_stale = stored.is_some_and(|data| !data.is_empty());
            if !is_stale || !lock(&self.sync.once).purged_retired.insert(retired.clone()) {
                continue;
            }
            self.sync.check(pass.generation)?;
            let base_rev = remote.revs.get(retired).copied().unwrap_or(0);
            let server = &self.sync.server;
            if let Err(err) = server
                .purge_retired_category(&self.auth, retired, base_rev)
                .await
            {
                tracing::warn!("[sync] purge retired category {retired} failed: {err}");
            }
        }
        Ok(())
    }
}
