mod filter;
mod merge;
mod meta;
mod server;
mod stats;

use serde::{Deserialize, Serialize};

pub(crate) use filter::{keep_local_sync_secrets, remote_needs_scrub, sanitize_incoming_category};
pub(crate) use filter::{pick_declared_keys, without_sync_secrets};
pub(crate) use merge::{merge_sync_conflict, merge_usenet_category_for_apply};
pub(crate) use meta::{mark_dirty_keys, SyncMeta};
pub(crate) use server::{CloudSyncHttp, RemoteSettings};
pub(crate) use stats::shared_stats;

pub(crate) const STATS_CATEGORY: &str = "stats";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    pub pushed: Vec<String>,
    pub pulled: Vec<String>,
    pub merged: Vec<String>,
    pub last_sync_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncStep {
    Skip,
    Pull,
    Push,
    Merge,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SyncSide {
    pub has_data: bool,
    pub timestamp: Option<u64>,
    pub rev: Option<u64>,
}

pub(crate) fn plan_category_sync(
    local: SyncSide,
    remote: SyncSide,
    dirty_keys: Option<&[String]>,
) -> SyncStep {
    let pull_if_any = if remote.has_data {
        SyncStep::Pull
    } else {
        SyncStep::Skip
    };
    let Some(remote_ts) = remote.timestamp else {
        return if local.has_data {
            SyncStep::Push
        } else {
            SyncStep::Skip
        };
    };
    if !local.has_data {
        return pull_if_any;
    }
    let Some(local_ts) = local.timestamp else {
        return pull_if_any;
    };
    let remote_changed = match remote.rev {
        None => remote_ts > local_ts,
        Some(rev) => rev != local.rev.unwrap_or(0),
    };
    let local_changed = match dirty_keys {
        Some(keys) => !keys.is_empty(),
        None => local_ts > remote_ts,
    };
    match (local_changed, remote_changed) {
        (true, true) if remote.rev.is_some() => SyncStep::Merge,
        (true, _) => SyncStep::Push,
        (false, true) => pull_if_any,
        (false, false) => SyncStep::Skip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_changed_means_merge() {
        let side = |timestamp, rev| SyncSide {
            has_data: true,
            timestamp: Some(timestamp),
            rev: Some(rev),
        };
        let dirty = ["theme".to_string()];
        let step = plan_category_sync(side(10, 1), side(20, 2), Some(&dirty));
        assert_eq!(step, SyncStep::Merge);
        let step = plan_category_sync(side(10, 2), side(20, 2), Some(&dirty));
        assert_eq!(step, SyncStep::Push);
        let step = plan_category_sync(side(10, 1), side(20, 2), Some(&[]));
        assert_eq!(step, SyncStep::Pull);
    }
}
