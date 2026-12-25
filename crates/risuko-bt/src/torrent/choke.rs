use super::*;

pub(super) fn next_optimistic(sorted_candidates: &[u32], current: Option<u32>) -> Option<u32> {
    if sorted_candidates.is_empty() {
        return None;
    }
    let next = match current {
        Some(cur) => sorted_candidates
            .iter()
            .copied()
            .find(|&pid| pid > cur)
            .unwrap_or(sorted_candidates[0]),
        None => sorted_candidates[0],
    };
    Some(next)
}

pub(super) fn adaptive_slots(sorted_rates: &[u64]) -> usize {
    let step = SLOT_RATE_STEP_BPS * CHOKE_EVAL_INTERVAL.as_secs();
    let mut threshold = step;
    let mut slots = 0usize;
    for &rate in sorted_rates {
        if rate < threshold {
            break;
        }
        threshold = threshold.saturating_add(step);
        slots += 1;
    }
    slots.clamp(MIN_UPLOAD_SLOTS, MAX_UPLOAD_SLOTS)
}

fn slots_for(candidates: &[(u32, u64)]) -> usize {
    let mut rates: Vec<u64> = candidates.iter().map(|&(_, r)| r).collect();
    rates.sort_unstable_by(|a, b| b.cmp(a));
    adaptive_slots(&rates)
}

pub(super) fn select_unchoked(
    mut candidates: Vec<(u32, u64)>,
    optimistic: Option<u32>,
    slots: usize,
) -> HashSet<u32> {
    let mut selected: HashSet<u32> = HashSet::new();
    if let Some(pid) = optimistic.filter(|pid| candidates.iter().any(|&(c, _)| c == *pid)) {
        selected.insert(pid);
        candidates.retain(|&(c, _)| c != pid);
    }
    candidates.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    selected.extend(candidates.into_iter().take(slots).map(|(pid, _)| pid));
    selected
}

pub(super) fn choke_rate(peer: &Peer, seeding: bool) -> u64 {
    if seeding {
        (peer.up_ewma + peer.uploaded_window.load(Ordering::Relaxed)) / 2
    } else if peer.snubbing {
        0
    } else {
        (peer.down_ewma + peer.downloaded_window) / 2
    }
}

pub(super) fn choose_optimistic(
    peers: &mut HashMap<u32, Peer>,
    current: Option<u32>,
) -> Option<u32> {
    let mut interested: Vec<u32> = peers
        .iter()
        .filter(|(_, p)| p.peer_interested)
        .map(|(&pid, _)| pid)
        .collect();
    interested.sort_unstable();
    let fresh = interested
        .iter()
        .rev()
        .copied()
        .find(|pid| peers.get(pid).is_some_and(|p| !p.optimistic_tried));
    let pick = fresh.or_else(|| next_optimistic(&interested, current));
    if let Some(peer) = pick.and_then(|pid| peers.get_mut(&pid)) {
        peer.optimistic_tried = true;
    }
    pick
}

fn set_choked(peer: &mut Peer, choke: bool) {
    let message = if choke {
        Message::Choke
    } else {
        Message::Unchoke
    };
    if peer.am_choking != choke && peer.cmd_tx.try_send(PeerCommand::Send(message)).is_ok() {
        peer.am_choking = choke;
        if choke {
            drop_choked_uploads(peer);
        }
    }
}

pub(super) fn run_choke_eval(
    peers: &mut HashMap<u32, Peer>,
    seeding: bool,
    optimistic: Option<u32>,
    reset_windows: bool,
) {
    let candidates: Vec<(u32, u64)> = peers
        .iter()
        .filter(|(_, p)| p.peer_interested)
        .map(|(&pid, p)| (pid, choke_rate(p, seeding)))
        .collect();
    let slots = slots_for(&candidates);
    let unchoke = select_unchoked(candidates, optimistic, slots);
    for (&pid, p) in peers.iter_mut() {
        set_choked(p, !unchoke.contains(&pid));
        p.optimistic_unchoke = !p.am_choking && optimistic == Some(pid);
        if reset_windows {
            p.down_ewma = (p.down_ewma + p.downloaded_window) / 2;
            p.up_ewma = (p.up_ewma + p.uploaded_window.load(Ordering::Relaxed)) / 2;
            p.downloaded_window = 0;
            p.uploaded_window.store(0, Ordering::Relaxed);
        }
    }
}

pub(super) fn fill_choke_slots(
    peers: &mut HashMap<u32, Peer>,
    seeding: bool,
    optimistic: Option<u32>,
) {
    let ranked: Vec<(u32, u64)> = peers
        .iter()
        .filter(|(_, p)| p.peer_interested)
        .map(|(&pid, p)| (pid, choke_rate(p, seeding)))
        .collect();
    let slots = slots_for(&ranked);
    let used = peers
        .iter()
        .filter(|(&pid, p)| !p.am_choking && p.peer_interested && optimistic != Some(pid))
        .count();
    let mut free = slots.saturating_sub(used);
    let mut waiting: Vec<(u32, u64)> = ranked
        .into_iter()
        .filter(|(pid, _)| peers.get(pid).is_some_and(|p| p.am_choking))
        .collect();
    waiting.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    if let Some(pos) = waiting.iter().position(|&(pid, _)| optimistic == Some(pid)) {
        let (pid, _) = waiting.remove(pos);
        if let Some(p) = peers.get_mut(&pid) {
            set_choked(p, false);
            p.optimistic_unchoke = !p.am_choking;
        }
    }
    for (pid, _) in waiting {
        if free == 0 {
            break;
        }
        if let Some(p) = peers.get_mut(&pid) {
            set_choked(p, false);
            if !p.am_choking {
                p.optimistic_unchoke = false;
                free -= 1;
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Choker {
    last_eval: Option<Instant>,
    last_rotate: Option<Instant>,
    pub(super) optimistic: Option<u32>,
    pub(super) dirty: bool,
}

impl Choker {
    pub(super) fn tick(&mut self, peers: &mut HashMap<u32, Peer>, seeding: bool, now: Instant) {
        let due = |last: &mut Option<Instant>, every: Duration| {
            now.duration_since(*last.get_or_insert(now)) >= every
        };
        let full = due(&mut self.last_eval, CHOKE_EVAL_INTERVAL);
        let rotate = due(&mut self.last_rotate, OPTIMISTIC_ROTATE_INTERVAL);
        if !self.dirty && !full {
            return;
        }
        self.dirty = false;
        let lost = self
            .optimistic
            .is_some_and(|pid| !peers.get(&pid).is_some_and(|p| p.peer_interested));
        if lost || (full && rotate) {
            self.last_rotate = Some(now);
            self.optimistic = choose_optimistic(peers, self.optimistic);
        }
        if full {
            self.last_eval = Some(now);
            run_choke_eval(peers, seeding, self.optimistic, true);
        } else {
            fill_choke_slots(peers, seeding, self.optimistic);
        }
    }
}
