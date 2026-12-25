use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use risuko_util::sync::{Mutex, MutexGuard};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::balance::{Lease, Reclaimed};

const MAX_FAILS: u32 = 3;
const FAIL_WINDOW: Duration = Duration::from_secs(300);

pub(super) struct Source {
    pub uri: String,
    pub endpoint: usize,
    pub settled: u64,
    resolved: Option<String>,
}

#[derive(Default)]
pub(super) struct Endpoint {
    pub key: String,
    pub active: usize,
    pub fails: u32,
    failed_at: Option<Instant>,
    pub rate: f64,
}

impl Endpoint {
    // A preference only: when every endpoint is failing, all of them are used again
    pub(super) fn is_failing(&self) -> bool {
        self.fails >= MAX_FAILS && self.failed_at.is_some_and(|at| at.elapsed() <= FAIL_WINDOW)
    }
}

pub(super) struct State {
    pub sources: Vec<Source>,
    pub endpoints: Vec<Endpoint>,
    pub leases: HashMap<usize, Lease>,
    pub reclaimed: Reclaimed,
    done: Vec<bool>,
    done_count: usize,
    first_free: usize,
    pub waiting: usize,
    pub is_endgame: bool,
}

pub(super) struct Plan {
    pub length: u64,
    pub piece_size: u64,
    pub per_server: usize,
    pub is_inorder: bool,
    pub can_rebalance: bool,
    written: Vec<AtomicU32>,
    state: Mutex<State>,
    pub changed: Notify,
}

pub(super) struct Assignment {
    pub piece: usize,
    pub source: usize,
    pub start: u64,
    pub end: u64,
    pub already: u32,
    pub uri: String,
    // Set when the request goes straight to where an earlier one was redirected
    pub redirected: Option<String>,
    pub stop: CancellationToken,
}

pub(super) enum Claim {
    Take(Box<Assignment>),
    Wait,
    Done,
}

fn endpoint_key(uri: &str) -> String {
    let Ok(url) = url::Url::parse(uri) else {
        return uri.to_string();
    };
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    match url.port_or_known_default() {
        Some(port) => format!("{host}:{port}"),
        None if host.is_empty() => uri.to_string(),
        None => host,
    }
}

pub(super) fn piece_size_for(length: u64, connections: usize) -> u64 {
    let target = length / (connections.max(1) as u64).saturating_mul(4);
    (target / super::PIECE_SIZE * super::PIECE_SIZE).clamp(super::PIECE_SIZE, super::MAX_PIECE_SIZE)
}

impl Plan {
    pub(super) fn new(
        length: u64,
        piece_size: u64,
        uris: &[String],
        per_server: usize,
        is_inorder: bool,
    ) -> Self {
        let count = length.div_ceil(piece_size) as usize;
        let mut endpoints: Vec<Endpoint> = Vec::new();
        let sources = uris
            .iter()
            .map(|uri| {
                let key = endpoint_key(uri);
                let endpoint = endpoints
                    .iter()
                    .position(|endpoint| endpoint.key == key)
                    .unwrap_or_else(|| {
                        endpoints.push(Endpoint {
                            key,
                            ..Endpoint::default()
                        });
                        endpoints.len() - 1
                    });
                Source {
                    uri: uri.clone(),
                    endpoint,
                    settled: 0,
                    resolved: None,
                }
            })
            .collect();
        Self {
            length,
            piece_size,
            per_server: per_server.max(1),
            is_inorder,
            can_rebalance: !is_inorder && endpoints.len() > 1,
            written: (0..count).map(|_| AtomicU32::new(0)).collect(),
            state: Mutex::new(State {
                sources,
                endpoints,
                leases: HashMap::new(),
                reclaimed: Reclaimed::default(),
                done: vec![false; count],
                done_count: 0,
                first_free: 0,
                waiting: 0,
                is_endgame: false,
            }),
            changed: Notify::new(),
        }
    }

    pub(super) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock()
    }

    pub(super) fn piece_count(&self) -> usize {
        self.written.len()
    }

    pub(super) fn endpoint_count(&self) -> usize {
        self.state().endpoints.len().max(1)
    }

    pub(super) fn offset(&self, piece: usize) -> u64 {
        piece as u64 * self.piece_size
    }

    pub(super) fn piece_len(&self, piece: usize) -> u32 {
        self.piece_size.min(self.length - self.offset(piece)) as u32
    }

    pub(super) fn written(&self, piece: usize) -> u32 {
        self.written[piece].load(Ordering::Relaxed)
    }

    pub(super) fn add_written(&self, piece: usize, bytes: u64) {
        self.written[piece].fetch_add(bytes as u32, Ordering::Relaxed);
    }

    pub(super) fn restore(&self, piece: usize, bytes: u32) -> u64 {
        if piece >= self.piece_count() {
            return 0;
        }
        let bytes = bytes.min(self.piece_len(piece));
        self.written[piece].store(bytes, Ordering::Relaxed);
        if bytes == self.piece_len(piece) {
            self.state().mark_done(piece);
        }
        u64::from(bytes)
    }

    pub(super) fn claim(&self, parent: &CancellationToken) -> Claim {
        let mut state = self.state();
        let count = self.piece_count();
        let free = (state.first_free..count)
            .find(|piece| !state.done[*piece] && !state.leases.contains_key(piece));
        let Some(piece) = free else {
            if state.done_count == count {
                return Claim::Done;
            }
            state.is_endgame = true;
            return Claim::Wait;
        };
        state.first_free = piece;
        let Some(source) = self.choose(&state) else {
            return Claim::Wait;
        };
        let already = self.written(piece);
        let stop = parent.child_token();
        let endpoint = state.sources[source].endpoint;
        state.endpoints[endpoint].active += 1;
        state.leases.insert(
            piece,
            Lease::new(source, already, self.piece_len(piece), stop.clone()),
        );
        let source_state = &state.sources[source];
        Claim::Take(Box::new(Assignment {
            piece,
            source,
            start: self.offset(piece) + u64::from(already),
            end: self.offset(piece) + u64::from(self.piece_len(piece)) - 1,
            already,
            uri: source_state.uri.clone(),
            redirected: source_state.resolved.clone(),
            stop,
        }))
    }

    pub(super) fn settle(&self, piece: usize) {
        let mut state = self.state();
        if let Some(lease) = state.leases.remove(&piece) {
            let done = self.written(piece).saturating_sub(lease.from);
            let source = &mut state.sources[lease.source];
            source.settled += u64::from(done);
            let endpoint = source.endpoint;
            let active = &mut state.endpoints[endpoint].active;
            *active = active.saturating_sub(1);
        }
        if self.written(piece) >= self.piece_len(piece) {
            state.mark_done(piece);
        } else {
            state.first_free = state.first_free.min(piece);
        }
        drop(state);
        self.changed.notify_waiters();
    }

    fn choose(&self, state: &State) -> Option<usize> {
        let are_all_failing = state.endpoints.iter().all(Endpoint::is_failing);
        let eligible: Vec<usize> = (0..state.sources.len())
            .filter(|&source| {
                let endpoint = &state.endpoints[state.sources[source].endpoint];
                endpoint.active < self.per_server && (are_all_failing || !endpoint.is_failing())
            })
            .collect();
        let first = *eligible.first()?;
        let active = |source: usize| state.endpoints[state.sources[source].endpoint].active;
        if !self.can_rebalance {
            return Some(match self.is_inorder {
                true => first,
                false => eligible.into_iter().min_by_key(|&source| active(source))?,
            });
        }
        let rates = self.rates(state, Instant::now());
        let rate = |source: usize| rates[state.sources[source].endpoint];
        if state.is_endgame {
            let fastest = eligible
                .iter()
                .copied()
                .filter(|&source| rate(source).is_some())
                .min_by(|&a, &b| rate(b).unwrap_or(0.0).total_cmp(&rate(a).unwrap_or(0.0)));
            if fastest.is_some() {
                return fastest;
            }
        }
        // An untried mirror counts as fast as the best measured one
        let best = rates.iter().flatten().copied().fold(0.0, f64::max);
        let fallback = if best > 0.0 { best } else { 1.0 };
        let load =
            |source: usize| (active(source) + 1) as f64 / rate(source).unwrap_or(fallback).max(1.0);
        eligible
            .into_iter()
            .min_by(|&a, &b| load(a).total_cmp(&load(b)))
    }

    pub(super) fn record_success(&self, source: usize, bytes: u64, secs: f64) {
        let mut state = self.state();
        let endpoint = state.sources[source].endpoint;
        let endpoint = &mut state.endpoints[endpoint];
        endpoint.fails = 0;
        endpoint.failed_at = None;
        // Without the first sample a very fast server would look as if it had no speed at all
        if secs > 0.001 || (endpoint.rate == 0.0 && bytes > 0) {
            let rate = bytes as f64 / secs.max(0.001);
            endpoint.rate = if endpoint.rate == 0.0 {
                rate
            } else {
                endpoint.rate * 0.7 + rate * 0.3
            };
        }
    }

    pub(super) fn record_failure(&self, source: usize) {
        let mut state = self.state();
        let endpoint = state.sources[source].endpoint;
        let endpoint = &mut state.endpoints[endpoint];
        if endpoint
            .failed_at
            .is_some_and(|at| at.elapsed() > FAIL_WINDOW)
        {
            endpoint.fails = 0;
        }
        endpoint.fails = endpoint.fails.saturating_add(1);
        endpoint.failed_at = Some(Instant::now());
    }

    // True once every endpoint is failing, so that no working mirror is kept waiting by a back-off
    pub(super) fn are_all_failing(&self) -> bool {
        self.state()
            .endpoints
            .iter()
            .all(|endpoint| endpoint.fails > 0)
    }

    pub(super) fn source(&self, source: usize) -> (String, Option<String>) {
        let state = self.state();
        let source = &state.sources[source];
        (source.uri.clone(), source.resolved.clone())
    }

    pub(super) fn record_redirect(&self, source: usize, final_url: &str) {
        let mut state = self.state();
        let source = &mut state.sources[source];
        if final_url != source.uri {
            source.resolved = Some(final_url.to_string());
        }
    }

    pub(super) fn forget_redirect(&self, source: usize) {
        self.state().sources[source].resolved = None;
    }

    pub(super) fn is_finished(&self) -> bool {
        self.state().done_count == self.piece_count()
    }

    pub(super) async fn wait_until_finished(&self) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.is_finished() {
                return;
            }
            changed.await;
        }
    }
}

impl State {
    fn mark_done(&mut self, piece: usize) {
        if !std::mem::replace(&mut self.done[piece], true) {
            self.done_count += 1;
        }
    }
}

#[cfg(test)]
mod tests;
