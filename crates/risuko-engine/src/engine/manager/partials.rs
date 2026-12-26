use super::*;
use crate::engine::part_claim::{is_reserved, swarm_partial_path};
use crate::engine::part_file::PART_SUFFIX;

pub(super) fn resource_key(uri: &str) -> &str {
    uri.split('#').next().unwrap_or(uri)
}

fn links(task: &DownloadTask) -> impl Iterator<Item = &str> {
    let listed = task.files.iter().filter_map(|file| file.uris.first());
    let listed = listed.map(|uri| uri.uri.as_str());
    let own = task.uris.first().map(String::as_str);
    own.into_iter().chain(listed).map(resource_key)
}

fn unfinished_others<'a>(
    tasks: &'a [DownloadTask],
    gid: &'a str,
) -> impl Iterator<Item = &'a DownloadTask> {
    tasks.iter().filter(move |task| {
        let is_over = match task.status {
            TaskStatus::Removed => true,
            // The files of a finished torrent keep their names
            TaskStatus::Complete => task.kind != TaskKind::Torrent,
            TaskStatus::Active
            | TaskStatus::Waiting
            | TaskStatus::Paused
            | TaskStatus::Error
            | TaskStatus::Scheduled => false,
        };
        task.gid != gid && !is_over
    })
}

// Each with the link it comes from
fn partials(task: &DownloadTask) -> Vec<(&str, String)> {
    fn link(file: &DownloadFile) -> &str {
        file.uris.first().map_or("", |uri| resource_key(&uri.uri))
    }
    match task.kind {
        // A torrent may name files of its own like a partial, and has no address
        TaskKind::Torrent => {
            let files = task.files.iter().map(|file| ("", file.path.clone()));
            files
                .filter(|(_, path)| path.ends_with(PART_SUFFIX))
                .collect()
        }
        TaskKind::Metalink => {
            let files = task.files.iter();
            files
                .filter(|file| file.completed_length > 0 && !file.has_all_bytes())
                .map(|file| (link(file), format!("{}{PART_SUFFIX}", file.path)))
                .collect()
        }
        _ => {
            let Some(part) = partial_of(task) else {
                return Vec::new();
            };
            let link = task.uris.first().map_or("", |uri| resource_key(uri));
            vec![(link, part.to_string_lossy().into_owned())]
        }
    }
}

// The same link may go on with what another task of it left
pub(super) async fn reserved_part_paths(tasks: &RevLock, gid: &str) -> Vec<String> {
    let tasks = tasks.read().await;
    let mine = tasks.iter().filter(|task| task.gid == gid);
    let own: HashSet<&str> = mine.flat_map(links).collect();
    unfinished_others(&tasks, gid)
        .flat_map(partials)
        .filter(|(link, _)| !own.contains(link))
        .map(|(_, path)| path)
        .collect()
}

pub(super) async fn is_partial_of_another(tasks: &RevLock, gid: &str, path: &Path) -> bool {
    let tasks = tasks.read().await;
    let others = unfinished_others(&tasks, gid).flat_map(partials);
    is_reserved(&Vec::from_iter(others.map(|(_, path)| path)), path)
}

pub(super) fn partial_of(task: &DownloadTask) -> Option<PathBuf> {
    let uri = task.uris.first()?;
    match task.kind {
        TaskKind::Http if task.completed_length > 0 => {
            Some(http::initial_part_path(&task.dir, &task.out, uri))
        }
        TaskKind::Ftp if task.completed_length > 0 => {
            crate::engine::ftp::initial_part_path(&task.dir, &task.out, uri)
        }
        TaskKind::Ed2k => Some(crate::engine::ed2k::partial::part_path(
            &ed2k_target(task)?.0,
        )),
        _ => task.swarm_partial(),
    }
}

fn recorded_ranges(map: &[u8], uri: &str) -> Option<crate::engine::segmented::RangeSet> {
    let (size, urn) = if crate::engine::adc::is_adc_uri(uri) {
        crate::engine::adc::download::content_for_uri(uri)?
    } else {
        crate::engine::gnutella::download::content_for_uri(uri)?
    };
    crate::engine::segmented::read_map(map, size, &urn)
}

async fn foreign_partial(tasks: &RevLock, gid: &str, uri: &str, dir: &str) -> Option<PathBuf> {
    let path = swarm_partial_path(uri, dir)?;
    if !path.exists() {
        return None;
    }
    let map = tokio::fs::read(crate::engine::segmented::map_path_for(&path))
        .await
        .ok();
    let map = map.as_deref();
    let mine = map.is_some_and(|map| recorded_ranges(map, uri).is_some());
    let holds_data = |task: &&DownloadTask| match map {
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
    let tasks = tasks.read().await;
    let others = unfinished_others(&tasks, gid).filter(holds_data);
    let foreign = others
        .flat_map(partials)
        .filter(|(link, _)| *link != resource_key(uri));
    is_reserved(&Vec::from_iter(foreign.map(|(_, part)| part)), &path).then_some(path)
}

pub(super) async fn claim_swarm_part(
    tasks: &Arc<RevLock>,
    gid: &str,
    uri: &str,
    dir: &str,
    cancel_token: &CancellationToken,
) -> Result<Option<PartClaim>, String> {
    let claim = match swarm_partial_path(uri, dir) {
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
