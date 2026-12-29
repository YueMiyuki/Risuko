use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::join_all;
use tokio::sync::Semaphore;

use crate::engine::part_claim::lexically_normalize;

pub(super) const MAX_LOOKUPS_PER_CALL: usize = 8;
pub(super) const MAX_LOOKUPS_PER_ROOT: usize = 4;

pub(super) fn lookup_root_key(folder: &Path) -> PathBuf {
    let normalized = lexically_normalize(folder);
    let mut comps = normalized.components();
    let mut out = PathBuf::new();
    match comps.next() {
        Some(std::path::Component::Prefix(prefix)) => {
            out.push(prefix.as_os_str());
            if let Some(root @ std::path::Component::RootDir) = comps.next() {
                out.push(root.as_os_str());
            }
        }
        Some(std::path::Component::RootDir) => {
            out.push(std::path::Component::RootDir.as_os_str());
            if let Some(first) = comps.next() {
                let first_str = first.as_os_str().to_string_lossy();
                out.push(first.as_os_str());
                if matches!(first_str.as_ref(), "volumes" | "Volumes" | "mnt" | "media") {
                    if let Some(second) = comps.next() {
                        out.push(second.as_os_str());
                    }
                }
            }
        }
        Some(other) => out.push(other.as_os_str()),
        None => {}
    }
    out
}

// A folder that does not answer, on a network drive that is gone, is only compared by its name
pub(super) async fn folder_keys(
    folders: HashSet<PathBuf>,
    limit: Duration,
    lookups: &'static Semaphore,
    key: impl Fn(&Path) -> PathBuf + Copy + Send + 'static,
) -> HashMap<PathBuf, PathBuf> {
    let deadline = tokio::time::Instant::now() + limit;
    let per_call = Arc::new(Semaphore::new(MAX_LOOKUPS_PER_CALL));
    let mut per_root: HashMap<PathBuf, Arc<Semaphore>> = HashMap::new();
    let keys = folders.into_iter().map(|folder| {
        let root_gate = per_root
            .entry(lookup_root_key(&folder))
            .or_insert_with(|| Arc::new(Semaphore::new(MAX_LOOKUPS_PER_ROOT)))
            .clone();
        let call_gate = per_call.clone();
        async move {
            let asked = folder.clone();
            let lookup = async move {
                let root_permit = root_gate.acquire_owned().await.ok()?;
                let call_permit = call_gate.acquire_owned().await.ok()?;
                let permit = lookups.acquire().await.ok()?;
                let answer = tokio::task::spawn_blocking(move || {
                    let (_root, _call, _global) = (root_permit, call_permit, permit);
                    key(&asked)
                });
                answer.await.ok()
            };
            let answer = tokio::time::timeout_at(deadline, lookup).await;
            let key = answer.ok().flatten();
            let key = key.unwrap_or_else(|| lexically_normalize(&folder));
            (folder, key)
        }
    });
    join_all(keys).await.into_iter().collect()
}
