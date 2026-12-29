use std::collections::BTreeMap;

use super::{DhtTarget, K};
use crate::core::Id20;

#[derive(Clone, Debug)]
pub(super) struct AnnounceTarget {
    pub(super) target: DhtTarget,
    pub(super) token: Vec<u8>,
    verified: bool,
}

pub(super) type AnnounceTargets = BTreeMap<(Id20, bool), AnnounceTarget>;

pub(super) fn record_announce_target(
    targets: &mut AnnounceTargets,
    distance: Id20,
    from: DhtTarget,
    token: Vec<u8>,
    verified: bool,
) {
    let v6 = from.is_v6();
    targets.insert(
        (distance, v6),
        AnnounceTarget {
            target: from,
            token,
            verified,
        },
    );
    let same_family = || targets.keys().filter(|(_, family)| *family == v6);
    if same_family().count() > K * 2 {
        if let Some(&farthest) = same_family().next_back() {
            targets.remove(&farthest);
        }
    }
}

pub(super) fn select_announce_targets(
    targets: AnnounceTargets,
    allow_v6: bool,
) -> Vec<(DhtTarget, Vec<u8>)> {
    let (mut v4, mut v6) = (Vec::new(), Vec::new());
    for ((_, is_v6), entry) in targets {
        if !is_v6 {
            v4.push(entry);
        } else if allow_v6 {
            v6.push(entry);
        }
    }
    [v4, v6]
        .into_iter()
        .flat_map(|mut family| {
            family.sort_by_key(|entry| !entry.verified);
            family.into_iter().take(K)
        })
        .map(|entry| (entry.target, entry.token))
        .collect()
}
