use std::sync::Arc;
use std::time::{Duration, Instant};

use risuko_util::sync::Mutex;

use super::plan::Plan;
use crate::engine::task::{ChunkProgress, MirrorStat, MirrorState};

const SPEED_WINDOW: Duration = Duration::from_millis(500);
pub(super) const MAX_SEGMENTS: usize = 1024;

impl Plan {
    pub(super) fn mirrors(&self) -> Vec<(String, u64, u32, bool)> {
        let state = self.state();
        let mut mirrors: Vec<_> = state
            .sources
            .iter()
            .map(|source| {
                let is_failing = state.endpoints[source.endpoint].is_failing();
                (source.uri.clone(), source.settled, 0, is_failing)
            })
            .collect();
        for (&piece, lease) in &state.leases {
            let mirror = &mut mirrors[lease.source];
            mirror.1 += u64::from(self.written(piece).saturating_sub(lease.from));
            mirror.2 += 1;
        }
        mirrors
    }

    pub(super) fn segments(&self, count: usize) -> Vec<ChunkProgress> {
        let count = (count.min(MAX_SEGMENTS) as u64).min(self.length);
        if count <= 1 {
            return Vec::new();
        }
        let size = self.length / count;
        let mut segments: Vec<ChunkProgress> = (0..count)
            .map(|index| ChunkProgress {
                completed: 0,
                total: if index + 1 == count {
                    self.length - size * index
                } else {
                    size
                },
            })
            .collect();
        for piece in 0..self.piece_count() {
            let mut at = self.offset(piece);
            let end = at + u64::from(self.written(piece).min(self.piece_len(piece)));
            while at < end {
                let index = (at / size).min(count - 1);
                let stop = if index + 1 == count {
                    end
                } else {
                    end.min((index + 1) * size)
                };
                segments[index as usize].completed += stop - at;
                at = stop;
            }
        }
        segments
    }
}

#[derive(Default)]
struct Watched {
    plan: Option<Arc<Plan>>,
    is_running: bool,
    sample: Option<(Instant, Vec<u64>)>,
    speeds: Vec<u64>,
}

#[derive(Default)]
pub struct Monitor(Mutex<Watched>);

pub(super) struct Running<'a>(&'a Monitor);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0 .0.lock().is_running = false;
    }
}

impl Monitor {
    pub(super) fn attach(&self, plan: Arc<Plan>) -> Running<'_> {
        *self.0.lock() = Watched {
            plan: Some(plan),
            is_running: true,
            ..Watched::default()
        };
        Running(self)
    }

    pub(super) fn clear(&self) {
        *self.0.lock() = Watched::default();
    }

    pub fn segments(&self, count: usize) -> Vec<ChunkProgress> {
        let plan = self.0.lock().plan.clone();
        plan.map_or_else(Vec::new, |plan| plan.segments(count))
    }

    pub fn mirrors(&self) -> Vec<MirrorStat> {
        let mut watched = self.0.lock();
        let Some(plan) = watched.plan.clone() else {
            return Vec::new();
        };
        let mirrors = plan.mirrors();
        let totals = || mirrors.iter().map(|mirror| mirror.1).collect::<Vec<_>>();
        let now = Instant::now();
        match &watched.sample {
            Some((at, _)) if now.duration_since(*at) < SPEED_WINDOW => {}
            Some((at, before)) => {
                let secs = now.duration_since(*at).as_secs_f64();
                watched.speeds = totals()
                    .iter()
                    .zip(before)
                    .map(|(total, before)| (total.saturating_sub(*before) as f64 / secs) as u64)
                    .collect();
                watched.sample = Some((now, totals()));
            }
            None => watched.sample = Some((now, totals())),
        }
        mirrors
            .into_iter()
            .enumerate()
            .map(|(index, (uri, completed, connections, is_failing))| {
                let is_running = watched.is_running;
                let connections = if is_running { connections } else { 0 };
                MirrorStat {
                    uri,
                    completed,
                    speed: watched
                        .speeds
                        .get(index)
                        .copied()
                        .filter(|_| is_running)
                        .unwrap_or(0),
                    connections,
                    state: if is_failing {
                        MirrorState::Failing
                    } else if connections > 0 {
                        MirrorState::Active
                    } else {
                        MirrorState::Idle
                    },
                }
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn watching(uris: &[String]) -> Self {
        let monitor = Self::default();
        let plan = Plan::new(1, super::PIECE_SIZE, uris, 1, false);
        monitor.0.lock().plan = Some(Arc::new(plan));
        monitor
    }
}
