use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinSet;
use tokio::time::Instant;

use super::hub::{HubError, Identity};
use super::link::HubInfo;
use super::proto;
use super::session::HubSession;
use super::sources::{Source, State};
use super::worker::{Report, Shared};
use crate::engine::job::Job;
use crate::engine::segmented::{blockcheck, stop_workers, Part};

const MAX_SEARCHES: u32 = 3;

#[derive(Clone, Copy)]
pub(super) struct Tuning {
    pub segment: u64,
    pub result_wait: Duration,
    pub request_wait: Duration,
    pub slot_retry: Duration,
    pub retry_base: Duration,
    pub body_timeout: Duration,
    pub tick: Duration,
    pub steady_session: Duration,
    pub kick_wait: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            segment: 4 * 1024 * 1024,
            result_wait: Duration::from_secs(30),
            request_wait: Duration::from_secs(30),
            slot_retry: Duration::from_secs(60),
            retry_base: Duration::from_secs(5),
            body_timeout: Duration::from_secs(60),
            tick: Duration::from_millis(500),
            steady_session: Duration::from_secs(60),
            kick_wait: Duration::from_secs(120),
        }
    }
}

pub(super) struct Fetch<'a> {
    pub hub: HubInfo,
    pub tth: String,
    pub map_id: String,
    pub size: u64,
    // The partial file is named after this, the finished one after `out_path`
    pub named_path: &'a Path,
    pub out_path: &'a Path,
    pub auto_rename: bool,
    pub identity: Identity,
    pub tuning: Tuning,
}

#[derive(Default)]
pub(super) struct Search {
    pub token: String,
    pub last_token: u32,
    pub count: u32,
    pub at: Option<Instant>,
}

pub(super) struct Swarm {
    pub shared: Arc<Shared>,
    pub session: HubSession,
    pub tuning: Tuning,
    pub sources: HashMap<String, Source>,
    // One number per client ID, so a banned user stays banned under a new session
    pub senders: HashMap<String, u32>,
    pub running: JoinSet<Report>,
    pub search: Search,
    pub has_unreachable: bool,
    pub last_error: Option<String>,
}

impl Swarm {
    fn is_search_due(&self) -> bool {
        let is_live = self
            .sources
            .values()
            .any(|source| !matches!(source.state, State::Dead));
        let has_waited = self
            .search
            .at
            .is_none_or(|at| at.elapsed() >= self.tuning.result_wait);
        !is_live && self.running.is_empty() && has_waited
    }

    fn no_source_reason(&mut self) -> String {
        if self.has_unreachable {
            return "the users who have this file cannot accept incoming connections, and neither can Risuko".into();
        }
        self.last_error
            .take()
            .unwrap_or_else(|| "no source has the requested file".into())
    }

    pub(super) fn next_token(&mut self) -> String {
        self.search.last_token = self.search.last_token.wrapping_add(1);
        self.search.last_token.to_string()
    }

    async fn search(&mut self) -> Result<(), HubError> {
        self.search.count += 1;
        self.search.at = Some(Instant::now());
        self.search.token = self.next_token();
        self.sources.clear();
        match &mut self.session.hub {
            Some(hub) => hub.search(&self.shared.tth, &self.search.token).await,
            None => Ok(()),
        }
    }

    async fn run(&mut self, job: &Job) -> Result<(), String> {
        let shared = self.shared.clone();
        let part = &shared.part;
        let mut tick = tokio::time::interval(self.tuning.tick);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            if shared.finished() {
                return Ok(());
            }
            if self.running.is_empty() && part.plan.lock().complete() && part.checks.known() {
                part.verify().await?;
                continue;
            }
            if self.session.rejoin_if_due(&mut self.last_error).await {
                // session IDs are the hub's, so users are searched again
                self.sources
                    .retain(|_, source| matches!(source.state, State::Active));
                self.search.at = None;
                self.search.count = self.search.count.min(MAX_SEARCHES - 1);
            }
            if self.running.is_empty() {
                if let Some(reason) = self.session.given_up(&self.last_error) {
                    return Err(reason);
                }
            }
            if self.session.hub.is_some() {
                let mut asked = Ok(());
                if self.is_search_due() {
                    if self.search.count >= MAX_SEARCHES {
                        return Err(self.no_source_reason());
                    }
                    asked = self.search().await;
                }
                if asked.is_ok() {
                    asked = self.request_connections().await;
                }
                if let Err(error) = asked {
                    self.session.lost(error, &mut self.last_error);
                    continue;
                }
            }
            job.progress
                .connections
                .store(self.running.len() as u32, Ordering::Relaxed);

            tokio::select! {
                () = part.cancel.cancelled() => return Err("cancelled".into()),
                _ = tick.tick() => {
                    part.save_if_changed().await;
                    self.expire_requests();
                }
                event = self.session.next_event() => match event {
                    Ok(event) => self.on_event(event),
                    Err(error) => self.session.lost(error, &mut self.last_error),
                },
                Some(joined) = self.running.join_next() => {
                    let report = joined.map_err(|error| format!("worker stopped: {error}"))?;
                    self.take(report)?;
                }
            }
        }
    }
}

async fn has_root(path: &Path, tth: &str, part: &Part) -> Result<bool, String> {
    let root = blockcheck::whole_file_root(path, &part.cancel).await?;
    Ok(proto::base32(&root).eq_ignore_ascii_case(tth))
}

pub(super) async fn download(
    job: &Job,
    fetch: Fetch<'_>,
    proxy: risuko_http::ProxyConnector,
) -> Result<PathBuf, String> {
    let tuning = fetch.tuning;
    let part = Part::open(job, fetch.named_path, fetch.size, fetch.map_id).await?;
    let shared = Arc::new(Shared {
        part,
        proxy: proxy.clone(),
        tth: fetch.tth,
        cid: fetch.identity.cid_text(),
        segment: AtomicU64::new(tuning.segment.max(1)),
        suspect: AtomicBool::new(false),
        body_timeout: tuning.body_timeout,
    });
    let part = &shared.part;
    let mut is_checked = false;
    let is_all_there = part.plan.lock().complete();
    if is_all_there {
        is_checked = has_root(&part.path, &shared.tth, part).await?;
        shared.suspect.store(!is_checked, Ordering::Relaxed);
    }
    if !is_checked {
        let session = HubSession::new(
            fetch.hub,
            fetch.identity,
            proxy,
            part.cancel.clone(),
            tuning,
        );
        let mut swarm = Swarm {
            shared: shared.clone(),
            session,
            tuning,
            sources: HashMap::new(),
            senders: HashMap::new(),
            running: JoinSet::new(),
            search: Search {
                last_token: rand::random::<u32>() >> 1,
                ..Search::default()
            },
            has_unreachable: false,
            last_error: None,
        };
        swarm.session.join(&mut swarm.last_error).await?;
        let outcome = swarm.run(job).await;
        stop_workers(&mut swarm.running, part.cancel.is_cancelled()).await;
        job.progress.connections.store(0, Ordering::Relaxed);
        if let Err(error) = outcome {
            part.save().await;
            return Err(error);
        }
        is_checked = part.checks.known();
    }
    if !is_checked && !has_root(&part.path, &shared.tth, part).await? {
        part.discard().await;
        return Err("the downloaded data does not match the file's hash (TTH)".into());
    }
    part.publish(fetch.out_path, fetch.auto_rename).await
}

#[cfg(test)]
mod tests;
