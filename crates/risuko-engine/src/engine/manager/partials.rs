use super::*;

pub(super) fn resource_key(uri: &str) -> &str {
    uri.split('#').next().unwrap_or(uri)
}

pub(super) async fn reserved_part_paths(
    tasks: &Arc<RevLock>,
    gid: &str,
    uri: Option<&str>,
) -> Vec<Value> {
    reserved_part_paths_where(tasks, gid, uri, |_| true).await
}

async fn reserved_part_paths_where(
    tasks: &Arc<RevLock>,
    gid: &str,
    uri: Option<&str>,
    counts: impl Fn(&DownloadTask) -> bool,
) -> Vec<Value> {
    let own = uri.map(resource_key);
    tasks
        .read()
        .await
        .iter()
        .filter(|task| {
            task.gid != gid
                && task.uris.first().map(|other| resource_key(other)) != own
                && !matches!(task.status, TaskStatus::Complete | TaskStatus::Removed)
                && counts(task)
        })
        .filter_map(|task| {
            let uri = task.uris.first()?;
            let part = match task.kind {
                TaskKind::Http | TaskKind::Metalink if task.completed_length > 0 => {
                    http::initial_part_path(&task.dir, &task.out, uri)
                }
                TaskKind::Ftp if task.completed_length > 0 => {
                    crate::engine::ftp::initial_part_path(&task.dir, &task.out, uri)?
                }
                TaskKind::Ed2k => crate::engine::ed2k::partial::part_path(&ed2k_target(task)?.0),
                TaskKind::Adc | TaskKind::Gnutella | TaskKind::G2 | TaskKind::Slsk => {
                    legacy_partial_path(uri, &task.dir)?
                }
                _ => return None,
            };
            Some(Value::String(part.to_string_lossy().into_owned()))
        })
        .collect()
}

pub(super) fn is_reserved(reserved: &[Value], path: &Path) -> bool {
    let target = crate::engine::part_claim::normalized_path_key(path);
    reserved.iter().filter_map(Value::as_str).any(|reserved| {
        crate::engine::part_claim::normalized_path_key(Path::new(reserved)) == target
    })
}

pub(super) fn legacy_partial_path(uri: &str, dir: &str) -> Option<PathBuf> {
    if crate::engine::adc::is_adc_uri(uri) {
        crate::engine::adc::download::partial_path_for_uri(uri, dir)
    } else if crate::engine::slsk::is_slsk_uri(uri) {
        crate::engine::slsk::partial_path_for_uri(uri, dir)
    } else {
        crate::engine::gnutella::download::partial_path_for_uri(uri, dir)
    }
}

fn recorded_ranges(map: &[u8], uri: &str) -> Option<crate::engine::gnutella::swarm::RangeSet> {
    let (size, urn) = if crate::engine::adc::is_adc_uri(uri) {
        crate::engine::adc::download::content_for_uri(uri)?
    } else {
        crate::engine::gnutella::download::content_for_uri(uri)?
    };
    crate::engine::gnutella::swarm::read_map(map, size, &urn)
}

async fn foreign_partial(tasks: &Arc<RevLock>, gid: &str, uri: &str, dir: &str) -> Option<PathBuf> {
    let path = legacy_partial_path(uri, dir)?;
    if !path.exists() {
        return None;
    }
    let map = tokio::fs::read(crate::engine::gnutella::swarm::map_path_for(&path))
        .await
        .ok();
    let map = map.as_deref();
    let mine = map.is_some_and(|map| recorded_ranges(map, uri).is_some());
    let holds_data = |task: &DownloadTask| match map {
        Some(map) if matches!(task.kind, TaskKind::Adc | TaskKind::Gnutella | TaskKind::G2) => {
            !mine
                && task
                    .uris
                    .first()
                    .and_then(|other| recorded_ranges(map, other))
                    .is_some_and(|done| done.total() > 0)
        }
        // eD2K counts only verified parts, so zero does not mean its partial is unused
        _ => {
            !task.seeder
                && (task.completed_length > 0
                    || task.kind == TaskKind::Ed2k && (!mine || task.status == TaskStatus::Active))
        }
    };
    let reserved = reserved_part_paths_where(tasks, gid, Some(uri), holds_data).await;
    is_reserved(&reserved, &path).then_some(path)
}

pub(super) async fn claim_legacy_part(
    tasks: &Arc<RevLock>,
    gid: &str,
    uri: &str,
    dir: &str,
    cancel_token: &CancellationToken,
) -> Result<Option<PartClaim>, String> {
    let claim = match legacy_partial_path(uri, dir) {
        Some(path) => Some(claim_part(&path, cancel_token).await.map_err(|error| {
            if cancel_token.is_cancelled() {
                "cancelled".to_string()
            } else {
                error
            }
        })?),
        None => None,
    };
    // checked under the claim, so a download that just let go of the file is seen
    match foreign_partial(tasks, gid, uri, dir).await {
        Some(path) => Err(format!(
            "{} belongs to another unfinished download",
            path.display()
        )),
        None => Ok(claim),
    }
}

pub(super) fn file_transfer_mirror(uris: &[String]) -> Option<&str> {
    uris.first()
        .map(String::as_str)
        .filter(|uri| crate::engine::ftp::is_ftp_uri(uri))
}

impl TaskManager {
    pub async fn paths_still_used(&self, deleted: &DeletedTasks) -> UsedPaths {
        deleted.paths_still_used(&self.tasks.read().await)
    }

    #[cfg(test)]
    pub(super) async fn is_path_claimed_by_other_task(
        &self,
        exclude_gid: &str,
        path: &Path,
    ) -> bool {
        let deleted = DeletedTasks {
            gids: vec![exclude_gid.to_string()],
            downloads: vec![crate::engine::part_claim::DeletedDownload {
                replaces_files: true,
                created_at: 0,
                info_hash: None,
                paths: vec![path.to_string_lossy().into_owned()],
            }],
        };
        let others = self.paths_still_used(&deleted).await;
        crate::engine::part_claim::PathClaims::new(others).claims(path)
    }
}

#[cfg(test)]
mod tests;
