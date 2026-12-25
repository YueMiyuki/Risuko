use super::*;

fn same_dir_path(a: &str, b: &str) -> bool {
    let pa = Path::new(a);
    let pb = Path::new(b);
    if pa == pb {
        return true;
    }
    std::fs::canonicalize(pa)
        .ok()
        .zip(std::fs::canonicalize(pb).ok())
        .is_some_and(|(ca, cb)| ca == cb)
}

fn prefixes_match_in_dir(dir: &str, a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.to_lowercase() != b.to_lowercase() {
        return false;
    }
    crate::engine::m3u8::dir_case_insensitivity(Path::new(dir)) != Some(false)
}

fn same_m3u8_temp_dir_namespace(a: &DownloadTask, b: &DownloadTask, gid: &str) -> bool {
    let a_uri = a.uris.first().map_or("", String::as_str);
    let b_uri = b.uris.first().map_or("", String::as_str);
    let pa = crate::engine::m3u8::temp_dir_prefix(gid, a_uri, &a.out);
    let pb = crate::engine::m3u8::temp_dir_prefix(gid, b_uri, &b.out);
    if pa != pb && pa.to_lowercase() != pb.to_lowercase() {
        return false;
    }
    same_dir_path(&a.dir, &b.dir) && prefixes_match_in_dir(&a.dir, &pa, &pb)
}

pub(super) fn same_m3u8_legacy_namespace(a: &DownloadTask, b: &DownloadTask) -> bool {
    let a_uri = a.uris.first().map_or("", String::as_str);
    let b_uri = b.uris.first().map_or("", String::as_str);
    let pa = crate::engine::m3u8::legacy_temp_dir_prefix(a_uri, &a.out);
    let pb = crate::engine::m3u8::legacy_temp_dir_prefix(b_uri, &b.out);
    if pa != pb && pa.to_lowercase() != pb.to_lowercase() {
        return false;
    }
    same_dir_path(&a.dir, &b.dir) && prefixes_match_in_dir(&a.dir, &pa, &pb)
}

pub(super) fn can_adopt_shared_m3u8_source(
    tasks: &[DownloadTask],
    gid: &str,
    source_gid: &str,
    dir: &str,
    uri: &str,
    out: &str,
    variant: Option<&str>,
) -> bool {
    let target_prefix = crate::engine::m3u8::temp_dir_prefix(source_gid, uri, out);
    let target_variant = variant.filter(|v| !v.is_empty());
    !tasks.iter().any(|other| {
        if other.gid == gid || !is_unfinished_m3u8(other) {
            return false;
        }
        let uses_source = other.gid == source_gid
            || other
                .m3u8_staging_migration
                .as_ref()
                .is_some_and(|m| m.source_gid == source_gid);
        if !uses_source {
            return false;
        }
        let other_uri = other.uris.first().map_or("", String::as_str);
        if other_uri != uri {
            return false;
        }
        let other_variant = other
            .options
            .get("m3u8-variant-url")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty());
        if matches!((other_variant, target_variant), (Some(a), Some(b)) if a != b) {
            return false;
        }
        let other_prefix = crate::engine::m3u8::temp_dir_prefix(source_gid, other_uri, &other.out);
        if other_prefix != target_prefix
            && other_prefix.to_lowercase() != target_prefix.to_lowercase()
        {
            return false;
        }
        same_dir_path(&other.dir, dir) && prefixes_match_in_dir(dir, &other_prefix, &target_prefix)
    })
}

pub(super) fn task_uses_m3u8_gid(other: &DownloadTask, task: &DownloadTask, gid: &str) -> bool {
    other.kind == TaskKind::M3u8
        && (other.gid == gid
            || other
                .m3u8_staging_migration
                .as_ref()
                .is_some_and(|m| m.source_gid == gid))
        && same_m3u8_temp_dir_namespace(other, task, gid)
}

fn merge_unique_sorted(target: &mut Vec<String>, items: impl IntoIterator<Item = String>) {
    for item in items {
        if !target.contains(&item) {
            target.push(item);
        }
    }
    target.sort();
}

fn derive_duplicate_gid(old_gid: &str, ordinal: usize, used: &HashSet<String>) -> String {
    use sha2::{Digest, Sha256};

    let mut attempt: u64 = 0;
    loop {
        let mut hasher = Sha256::new();
        hasher.update(b"risuko-duplicate-gid");
        hasher.update((old_gid.len() as u64).to_le_bytes());
        hasher.update(old_gid.as_bytes());
        hasher.update((ordinal as u64).to_le_bytes());
        hasher.update(attempt.to_le_bytes());
        let digest = hasher.finalize();
        let candidate = hex::encode(&digest[..8]);
        if !used.contains(&candidate) {
            return candidate;
        }
        attempt = attempt.wrapping_add(1);
    }
}

fn is_unfinished_m3u8(task: &DownloadTask) -> bool {
    task.kind == TaskKind::M3u8
        && !matches!(task.status, TaskStatus::Complete | TaskStatus::Removed)
}

#[cfg(test)]
fn deduplicate_session_gids(tasks: &mut [DownloadTask]) -> bool {
    deduplicate_session_gids_with_markers(tasks).0
}

pub(super) fn deduplicate_session_gids_with_markers(
    tasks: &mut [DownloadTask],
) -> (bool, Vec<(String, Vec<String>)>) {
    let mut all_gids: HashSet<String> = HashSet::with_capacity(tasks.len());
    let mut has_duplicate_gids = false;
    let mut has_pending_migration = false;
    for task in tasks.iter() {
        if !all_gids.insert(task.gid.clone()) {
            has_duplicate_gids = true;
        }
        if task.m3u8_staging_migration.is_some() {
            has_pending_migration = true;
        }
    }
    if !has_duplicate_gids && !has_pending_migration {
        return (false, Vec::new());
    }
    for task in tasks.iter() {
        if let Some(mig) = task.m3u8_staging_migration.as_ref() {
            if !mig.source_gid.is_empty() {
                all_gids.insert(mig.source_gid.clone());
            }
        }
    }

    let mut seen: HashMap<String, usize> = HashMap::with_capacity(tasks.len());
    let mut duplicate_ordinals: HashMap<String, usize> = HashMap::new();
    let mut changed = false;
    let mut completed_markers: Vec<(String, Vec<String>)> = Vec::new();

    for idx in 0..tasks.len() {
        let old_gid = tasks[idx].gid.clone();
        if seen.contains_key(&old_gid) {
            let ordinal = {
                let count = duplicate_ordinals.entry(old_gid.clone()).or_insert(0);
                *count += 1;
                *count
            };
            let fresh = derive_duplicate_gid(&old_gid, ordinal, &all_gids);
            all_gids.insert(fresh.clone());
            tracing::warn!(
                "Session contained duplicate GID {}; reassigning duplicate task to {}",
                old_gid,
                fresh
            );
            tasks[idx].gid = fresh.clone();
            seen.insert(fresh.clone(), idx);
            changed = true;

            if is_unfinished_m3u8(&tasks[idx]) {
                let shared_with_owner = tasks.iter().enumerate().any(|(j, other)| {
                    j != idx
                        && is_unfinished_m3u8(other)
                        && task_uses_m3u8_gid(other, &tasks[idx], &old_gid)
                });
                if shared_with_owner {
                    tasks[idx].m3u8_staging_migration = Some(M3u8StagingMigration {
                        source_gid: old_gid,
                        shared_with_owner: true,
                        migrated_dirs: Vec::new(),
                        blocked_dirs: Vec::new(),
                    });
                } else {
                    let uri = tasks[idx].uris.first().map_or("", String::as_str);
                    let outcome = crate::engine::m3u8::migrate_temp_dirs(
                        &old_gid,
                        &fresh,
                        &tasks[idx].dir,
                        uri,
                        &tasks[idx].out,
                    );
                    if outcome.is_complete() {
                        if !outcome.migrated_dirs.is_empty() {
                            completed_markers.push((tasks[idx].dir.clone(), outcome.migrated_dirs));
                        }
                        tasks[idx].m3u8_staging_migration = None;
                    } else {
                        tracing::warn!(
                            "M3U8 temp dir migration {} -> {} incomplete (migrated={}, failed={}, read_failed={})",
                            old_gid,
                            fresh,
                            outcome.migrated,
                            outcome.failed,
                            outcome.read_failed,
                        );
                        tasks[idx].m3u8_staging_migration = Some(M3u8StagingMigration {
                            source_gid: old_gid,
                            shared_with_owner: false,
                            migrated_dirs: outcome.migrated_dirs,
                            blocked_dirs: outcome.blocked_dirs,
                        });
                    }
                }
            } else if tasks[idx].kind != TaskKind::M3u8 {
                tasks[idx].m3u8_staging_migration = None;
            }
        } else if is_unfinished_m3u8(&tasks[idx]) {
            if let Some(prev) = tasks[idx].m3u8_staging_migration.clone() {
                if prev.source_gid.is_empty() || prev.source_gid == old_gid {
                    tasks[idx].m3u8_staging_migration = None;
                    changed = true;
                } else {
                    let shared = tasks.iter().enumerate().any(|(j, other)| {
                        j != idx
                            && is_unfinished_m3u8(other)
                            && task_uses_m3u8_gid(other, &tasks[idx], &prev.source_gid)
                    });
                    if shared {
                        let mut next = prev;
                        next.shared_with_owner = true;
                        let mut promoted = Vec::new();
                        next.blocked_dirs.retain(|d| {
                            if crate::engine::m3u8::has_migration_marker_for(
                                &tasks[idx].dir,
                                d,
                                &next.source_gid,
                                &old_gid,
                            ) {
                                promoted.push(d.clone());
                                false
                            } else {
                                true
                            }
                        });
                        merge_unique_sorted(&mut next.migrated_dirs, promoted);
                        if tasks[idx].m3u8_staging_migration.as_ref() != Some(&next) {
                            tasks[idx].m3u8_staging_migration = Some(next);
                            changed = true;
                        }
                    } else {
                        let uri = tasks[idx].uris.first().map_or("", String::as_str);
                        let outcome = crate::engine::m3u8::migrate_temp_dirs(
                            &prev.source_gid,
                            &old_gid,
                            &tasks[idx].dir,
                            uri,
                            &tasks[idx].out,
                        );
                        let is_complete = outcome.is_complete();
                        let migrated = outcome.migrated;
                        let failed = outcome.failed;
                        let read_failed = outcome.read_failed;
                        let mut next = prev;
                        next.shared_with_owner = false;
                        merge_unique_sorted(&mut next.migrated_dirs, outcome.migrated_dirs);
                        let case_insensitive =
                            crate::engine::m3u8::dir_case_insensitivity(Path::new(&tasks[idx].dir))
                                == Some(true);
                        next.blocked_dirs.retain(|d| {
                            let owned = next.migrated_dirs.iter().any(|m| {
                                m == d || (case_insensitive && m.to_lowercase() == d.to_lowercase())
                            });
                            !owned && Path::new(&tasks[idx].dir).join(d).exists()
                        });
                        merge_unique_sorted(&mut next.blocked_dirs, outcome.blocked_dirs);
                        if is_complete && next.blocked_dirs.is_empty() {
                            if !next.migrated_dirs.is_empty() {
                                completed_markers
                                    .push((tasks[idx].dir.clone(), next.migrated_dirs));
                            }
                            tasks[idx].m3u8_staging_migration = None;
                            changed = true;
                        } else {
                            if !is_complete {
                                tracing::warn!(
                                    "Pending M3U8 temp dir migration {} -> {} still incomplete (migrated={}, failed={}, read_failed={})",
                                    next.source_gid,
                                    old_gid,
                                    migrated,
                                    failed,
                                    read_failed,
                                );
                            }
                            if tasks[idx].m3u8_staging_migration.as_ref() != Some(&next) {
                                tasks[idx].m3u8_staging_migration = Some(next);
                                changed = true;
                            }
                        }
                    }
                }
            }
            seen.insert(old_gid, idx);
        } else {
            if tasks[idx].kind != TaskKind::M3u8
                && tasks[idx].m3u8_staging_migration.take().is_some()
            {
                changed = true;
            }
            seen.insert(old_gid, idx);
        }
    }

    (changed, completed_markers)
}

impl TaskManager {
    pub async fn save_session(&self) -> Result<(), String> {
        if !self.has_unsaved_session() {
            return Ok(());
        }
        let gate = self.save_gate.clone().lock_owned().await;
        if !self.has_unsaved_session() {
            return Ok(());
        }
        let (rev, data) = {
            let tasks = self.tasks.read().await;
            (self.tasks.rev(), SessionManager::encode(&tasks)?)
        };
        let session = self.session.clone();
        // The write outlives a cancelled caller, so it has to own the gate
        let (_gate, written) = tokio::task::spawn_blocking(move || {
            let written = session.write(&data);
            (gate, written)
        })
        .await
        .map_err(|e| format!("session save task failed: {e}"))?;
        written?;
        self.saved_rev.store(rev, Ordering::Relaxed);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
