use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::net::SocketAddrV4;
use std::sync::Arc;

use risuko_util::sync::Mutex;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tokio::task::{JoinError, JoinSet};
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

use super::peer::{PeerError, PeerOutcome};
use super::sources::{Candidate, SourceBook, MAX_TRACKED_SOURCES};

pub(super) const MAX_ACTIVE_DIALS: usize = 64;
pub(super) const MAX_WAITING_SOURCES: usize = 300;
const FILE_REASK_INTERVAL: Duration = Duration::from_secs(29 * 60);
const FILE_REASK_JITTER_SECS: u64 = 120;
const VERIFY_RECHECK_DELAY: Duration = Duration::from_secs(30);

fn reask_delay() -> Duration {
    use rand::RngExt;
    FILE_REASK_INTERVAL + Duration::from_secs(rand::rng().random_range(0..=FILE_REASK_JITTER_SECS))
}

// a source to dial again later
struct Parked {
    candidate: Candidate,
    // set when the peer put us in its queue, so it may offer the slot by dialling us
    asked: Option<Instant>,
    due: Instant,
}

struct State {
    book: SourceBook,
    ready: VecDeque<Candidate>,
    parked: HashMap<SocketAddrV4, Parked>,
    sessions: usize,
}

impl State {
    // moves what is due into the dial queue and says when to look again
    fn release_due(&mut self, now: Instant) -> Option<Instant> {
        let due: Vec<SocketAddrV4> = self
            .parked
            .iter()
            .filter(|(_, parked)| parked.due <= now)
            .map(|(addr, _)| *addr)
            .collect();
        for addr in due {
            if self.ready.len() >= MAX_WAITING_SOURCES {
                break;
            }
            if let Some(parked) = self.parked.remove(&addr) {
                self.ready.push_back(parked.candidate);
            }
        }
        // a full queue is drained by the dials, which wake the loop themselves
        (self.ready.len() < MAX_WAITING_SOURCES)
            .then(|| self.parked.values().map(|parked| parked.due).min())
            .flatten()
    }

    fn park(&mut self, candidate: Candidate, asked: Option<Instant>, delay: Duration) {
        let now = Instant::now();
        let addr = candidate.addr;
        if self.parked.len() >= MAX_WAITING_SOURCES && !self.parked.contains_key(&addr) {
            self.book.defer(addr, now, delay);
            return;
        }
        self.book.answered(addr);
        self.parked.insert(
            addr,
            Parked {
                candidate,
                asked,
                due: now + delay,
            },
        );
    }

    fn ended(&mut self, candidate: Candidate, result: Result<PeerOutcome, PeerError>) {
        let addr = candidate.addr;
        match result {
            Ok(PeerOutcome::Finished) | Err(PeerError::Misconduct(_)) => self.book.done(addr),
            Ok(PeerOutcome::Queued(rank)) => {
                tracing::debug!("[ed2k] Peer {addr} queued us at rank {rank}");
                let asked = self.book.last_asked(addr);
                self.park(candidate, asked, reask_delay());
            }
            Ok(PeerOutcome::RateLimited | PeerOutcome::NothingNeeded) => {
                self.park(candidate, None, reask_delay());
            }
            Ok(PeerOutcome::Recheck) => self.park(candidate, None, VERIFY_RECHECK_DELAY),
            Err(PeerError::Failed(error)) => {
                tracing::debug!("[ed2k] Peer {addr} failed: {error}");
                self.book.failed(addr, Instant::now());
            }
        }
    }
}

// decides which source of one download is dialled and when
pub(crate) struct Scheduler {
    state: Mutex<State>,
    changed: Notify,
    // for the server walk: a session ended or the Kad search stopped
    pub(super) progressed: Notify,
    cancel: CancellationToken,
    allow_loopback_link: bool,
}

type Ended = (Candidate, Result<PeerOutcome, PeerError>);

impl Scheduler {
    pub(super) fn new(cancel: CancellationToken, allow_loopback_link: bool) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                book: SourceBook::new(MAX_TRACKED_SOURCES),
                ready: VecDeque::new(),
                parked: HashMap::new(),
                sessions: 0,
            }),
            changed: Notify::new(),
            progressed: Notify::new(),
            cancel,
            allow_loopback_link,
        })
    }

    pub(super) fn submit(&self, candidate: Candidate) -> bool {
        if self.cancel.is_cancelled() || !candidate.is_usable(self.allow_loopback_link, cfg!(test))
        {
            return false;
        }
        {
            let mut state = self.state.lock();
            if state.ready.len() >= MAX_WAITING_SOURCES
                || !state.book.admit(candidate.addr, Instant::now())
            {
                return false;
            }
            state.ready.push_back(candidate);
        }
        self.changed.notify_one();
        true
    }

    pub(super) async fn run<F>(
        self: Arc<Self>,
        session: impl Fn(Candidate, OwnedSemaphorePermit) -> F,
    ) where
        F: Future<Output = Result<PeerOutcome, PeerError>> + Send + 'static,
    {
        let dials = Arc::new(Semaphore::new(MAX_ACTIVE_DIALS));
        let mut sessions: JoinSet<Ended> = JoinSet::new();
        loop {
            let (has_ready, next_due) = {
                let mut state = self.state.lock();
                let next_due = state.release_due(Instant::now());
                (!state.ready.is_empty(), next_due)
            };
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => break,
                Some(ended) = sessions.join_next() => self.ended(ended),
                Ok(permit) = dials.clone().acquire_owned(), if has_ready => {
                    let candidate = {
                        let mut state = self.state.lock();
                        let candidate = state.ready.pop_front();
                        state.sessions += usize::from(candidate.is_some());
                        candidate
                    };
                    if let Some(candidate) = candidate {
                        let work = session(candidate, permit);
                        sessions.spawn(async move { (candidate, work.await) });
                    }
                }
                _ = self.changed.notified() => {}
                _ = async {
                    match next_due {
                        Some(due) => tokio::time::sleep_until(due).await,
                        None => std::future::pending().await,
                    }
                } => {}
            }
        }
        while sessions.join_next().await.is_some() {}
    }

    fn ended(&self, ended: Result<Ended, JoinError>) {
        {
            let mut state = self.state.lock();
            state.sessions -= 1;
            match ended {
                Ok((candidate, result)) => state.ended(candidate, result),
                Err(e) => tracing::warn!("[ed2k] Peer task failed: {e}"),
            }
        }
        self.progressed.notify_one();
    }

    pub(super) fn may_ask(&self, addr: SocketAddrV4) -> bool {
        self.state.lock().book.may_ask(addr, Instant::now())
    }

    pub(crate) fn asked(&self, addr: SocketAddrV4) -> Option<Instant> {
        self.state.lock().parked.get(&addr)?.asked
    }

    // the peer offered a slot, so dial it now
    pub(crate) fn hasten(&self, addr: SocketAddrV4) {
        match self.state.lock().parked.get_mut(&addr) {
            Some(parked) => parked.due = Instant::now(),
            None => return,
        }
        self.changed.notify_one();
    }

    pub(super) fn sessions(&self) -> usize {
        self.state.lock().sessions
    }

    pub(super) fn found_source(&self) -> bool {
        !self.state.lock().book.is_empty()
    }

    // nothing dialled, waiting to be dialled or due later
    pub(super) fn is_idle(&self) -> bool {
        let state = self.state.lock();
        state.sessions == 0 && state.ready.is_empty() && state.parked.is_empty()
    }
}

#[cfg(test)]
mod tests;
