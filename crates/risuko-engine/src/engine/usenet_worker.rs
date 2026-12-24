use crate::engine::archive_pipeline::{cleanup_after_success, CleanupMode};
use crate::engine::task::{DownloadTask, UsenetRepairFailure, UsenetTaskData, UsenetTaskFile};
use crate::engine::usenet::{
    deferred_par2_volumes, file_role, FileRole, NzbSegment, UsenetCredentialResolver,
    UsenetCredentials, UsenetProviderProfile,
};
use crate::engine::usenet_par2::{
    platform_limits, verify_or_repair_with_cancel, Par2Error, Par2InputFile, Par2RepairRequest,
    VerifyMemo,
};
use crate::engine::usenet_pipeline::{
    assemble_file_with_report_with_limits_at_offset, decode_yenc_part, mark_par2_repaired,
    partial_path, resume_sidecar_matches, resume_sidecar_path, ArticleFetchError, ArticleSource,
    AssemblyReport, DecodedYencPart, ResumeSidecar, YencAssemblyBudget, YencAssemblyLimits,
};
use crate::engine::usenet_transport::{
    canonical_message_id, NntpConnection, NntpError, ProviderConnectionCapacityRegistry,
    ProviderConnectionLease, ProviderPool,
};
#[cfg(test)]
use crate::engine::EmptyUsenetCredentialResolver;
use risuko_bt::limiter::Throttle;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::fs;
use std::fs::TryLockError;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, Mutex as AsyncMutex, Notify};
use tokio_util::sync::CancellationToken;

const WARNING_CLEANUP_INCOMPLETE: &str = "cleanup-incomplete";
const WARNING_PAR2_UNVERIFIED: &str = "par2-unverified";

pub(crate) struct UsenetDownloadOutput {
    pub(crate) path: PathBuf,
    pub(crate) outputs: Vec<(usize, PathBuf)>,
    pub(crate) warning: Option<&'static str>,
}

#[derive(Debug)]
pub(crate) struct UsenetDownloadError {
    message: String,
    repair_failure: Option<UsenetRepairFailure>,
}

impl UsenetDownloadError {
    fn from_par2_error(error: Par2Error, unavailable: &[String]) -> Self {
        let repair_failure = match &error {
            Par2Error::InsufficientRecovery { needed, available } => Some(UsenetRepairFailure {
                needed_blocks: *needed,
                available_blocks: *available,
                partials_retained: true,
            }),
            _ => None,
        };
        Self {
            message: format!("{error}; unavailable segments: {}", unavailable.join(", ")),
            repair_failure,
        }
    }

    pub(crate) fn repair_failure(&self) -> Option<&UsenetRepairFailure> {
        self.repair_failure.as_ref()
    }
}

impl From<String> for UsenetDownloadError {
    fn from(message: String) -> Self {
        Self {
            message,
            repair_failure: None,
        }
    }
}

impl fmt::Display for UsenetDownloadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for UsenetDownloadError {}

struct NntpArticleSource {
    pool: Arc<ProviderPool>,
    resolver: Arc<dyn UsenetCredentialResolver>,
    connection_capacity: Arc<ProviderConnectionCapacityRegistry>,
    profile_sessions: ProfileSessionCache,
    in_flight: AtomicUsize,
    preferred_profile_id: Mutex<Option<String>>,
    active_time: ActiveTimeTracker,
    max_active_seconds: u64,
    cancel: CancellationToken,
    proxy: Option<risuko_http::ProxyConnector>,
    throttle: Throttle,
    received: Arc<AtomicU64>,
    pipeline_depth: usize,
    retry_backoff: &'static [Duration],
    dials: CancellationToken,
}

impl Drop for NntpArticleSource {
    fn drop(&mut self) {
        self.dials.cancel();
    }
}

pub(crate) const PIPELINE_DEPTH: usize = 3;
const RETRY_BACKOFF: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];
const SPARE_DIAL_HOLDOFF: Duration = Duration::from_secs(10);

#[derive(Default)]
struct ProfileSessionCache {
    sessions: Mutex<HashMap<String, Arc<ProfileSession>>>,
}

#[derive(Default)]
struct ProfileSession {
    credentials: AsyncMutex<Option<Option<UsenetCredentials>>>,
    idle: Mutex<Vec<LeasedNntpConnection>>,
    returned: Notify,
    pipeline: Mutex<PipelineState>,
}

enum ArticleReply {
    Article(Vec<u8>),
    Failed(NntpError),
    Retry(NntpError),
    Requeue,
}

struct QueuedArticle {
    seq: u64,
    message_id: String,
    fresh_only: bool,
    reply: oneshot::Sender<ArticleReply>,
}

#[derive(Default)]
struct PipelineState {
    queue: VecDeque<QueuedArticle>,
    drivers: usize,
    connected: usize,
    inflight: usize,
    next_seq: u64,
    spare_after: Option<Instant>,
    refused: Option<NntpError>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NewDriver {
    None,
    Required,
    Spare,
}

impl PipelineState {
    fn held_off(&self) -> bool {
        self.spare_after.is_some_and(|at| at > Instant::now())
    }

    // After a refusal one login at a time finds out whether the provider takes more again
    fn may_dial(&mut self) -> bool {
        let free = !self.held_off();
        if free && self.spare_after.is_some() {
            self.spare_after = Some(Instant::now() + SPARE_DIAL_HOLDOFF);
        }
        free
    }
}

impl ProfileSession {
    fn take_idle(&self) -> Option<LeasedNntpConnection> {
        self.idle
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pop()
    }

    fn put_idle(&self, connection: LeasedNntpConnection) {
        self.idle
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(connection);
        self.returned.notify_one();
    }

    fn has_idle(&self) -> bool {
        !self
            .idle
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty()
    }

    fn pipeline(&self) -> std::sync::MutexGuard<'_, PipelineState> {
        self.pipeline
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn enqueue(
        &self,
        message_id: &str,
        fresh_only: bool,
        depth: usize,
        max_connections: usize,
    ) -> (u64, NewDriver, oneshot::Receiver<ArticleReply>) {
        let (reply, receiver) = oneshot::channel();
        let mut state = self.pipeline();
        let seq = state.next_seq;
        state.next_seq += 1;
        let held_off = state.held_off();
        let has_room = state.drivers * depth > state.queue.len() + state.inflight;
        let served = has_room || (state.connected > 0 && held_off);
        let driver = if fresh_only || !served {
            NewDriver::Required
        } else if state.drivers < max_connections && (!held_off || self.has_idle()) {
            NewDriver::Spare
        } else {
            NewDriver::None
        };
        if driver != NewDriver::None {
            state.drivers += 1;
        }
        state.queue.push_back(QueuedArticle {
            seq,
            message_id: message_id.to_string(),
            fresh_only,
            reply,
        });
        (seq, driver, receiver)
    }

    fn login_accepted(&self, hold: Option<Instant>) {
        let mut state = self.pipeline();
        // A refusal that came while this login was under way still counts
        if state.spare_after == hold {
            state.spare_after = None;
        }
    }

    fn release_refused(&self, error: &NntpError) {
        let stranded = {
            let mut state = self.pipeline();
            // A busy capacity gate is not the provider's failure
            if !matches!(error, NntpError::CapacityUnavailable) {
                state.spare_after = Some(Instant::now() + SPARE_DIAL_HOLDOFF);
                if state.connected == 0 && !self.has_idle() {
                    state.refused = error.as_refused_login();
                }
            }
            Self::release_driver_locked(&mut state, 0, false)
        };
        Self::notify_stranded(stranded);
    }

    fn withdraw(&self, seq: u64) -> bool {
        let mut state = self.pipeline();
        match state.queue.iter().position(|item| item.seq == seq) {
            Some(index) => {
                state.queue.remove(index);
                true
            }
            None => false,
        }
    }

    fn release_driver(&self, inflight: usize) {
        let stranded = {
            let mut state = self.pipeline();
            Self::release_driver_locked(&mut state, inflight, false)
        };
        Self::notify_stranded(stranded);
    }

    fn release_connected_driver(&self, inflight: usize) {
        let stranded = {
            let mut state = self.pipeline();
            Self::release_driver_locked(&mut state, inflight, true)
        };
        Self::notify_stranded(stranded);
    }

    fn release_driver_locked(
        state: &mut PipelineState,
        inflight: usize,
        was_connected: bool,
    ) -> Option<(VecDeque<QueuedArticle>, Option<NntpError>)> {
        state.drivers = state.drivers.saturating_sub(1);
        if was_connected {
            state.connected = state.connected.saturating_sub(1);
        }
        state.inflight = state.inflight.saturating_sub(inflight);
        if state.drivers > 0 {
            return None;
        }
        Some((std::mem::take(&mut state.queue), state.refused.take()))
    }

    fn notify_stranded(stranded: Option<(VecDeque<QueuedArticle>, Option<NntpError>)>) {
        let Some((queue, refused)) = stranded else {
            return;
        };
        for item in queue {
            // Each article asking the provider again would only collect the same refusal
            let refused = refused.as_ref().and_then(NntpError::as_refused_login);
            let reply = refused.map_or(ArticleReply::Requeue, ArticleReply::Failed);
            let _ = item.reply.send(reply);
        }
    }

    fn take_batch(
        &self,
        depth: usize,
        skip_fresh: bool,
        held: usize,
        leased: &mut Option<LeasedNntpConnection>,
    ) -> Option<Vec<QueuedArticle>> {
        let mut state = self.pipeline();
        state.queue.retain(|item| !item.reply.is_closed());
        let share = (state.queue.len() + state.inflight).div_ceil(state.drivers.max(1));
        let room = depth.min(share).saturating_sub(held);
        let mut batch = Vec::new();
        let mut index = 0;
        while batch.len() < room && index < state.queue.len() {
            if skip_fresh && state.queue[index].fresh_only {
                index += 1;
                continue;
            }
            if let Some(item) = state.queue.remove(index) {
                batch.push(item);
            }
        }
        state.inflight += batch.len();
        if batch.is_empty() && held == 0 {
            state.drivers = state.drivers.saturating_sub(1);
            state.connected = state.connected.saturating_sub(1);
            if let Some(connection) = leased.take() {
                // A queued retry may be waiting for this connection's capacity
                if state.queue.is_empty() {
                    self.put_idle(connection);
                }
            }
            // With no stream left, a retry this one skipped would never be served
            if state.drivers == 0 {
                for item in state.queue.drain(..) {
                    let _ = item.reply.send(ArticleReply::Requeue);
                }
            }
            return None;
        }
        Some(batch)
    }

    fn clear_idle(&self) {
        let drained =
            std::mem::take(&mut *self.idle.lock().unwrap_or_else(|error| error.into_inner()));
        drop(drained);
    }
}

struct LeasedNntpConnection {
    connection: NntpConnection,
    _capacity_lease: ProviderConnectionLease,
}

impl ProfileSessionCache {
    fn session_for(&self, profile_id: &str) -> Arc<ProfileSession> {
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entry(profile_id.to_string())
            .or_default()
            .clone()
    }

    fn discard_connections_except(&self, profile_id: &str) {
        let other_sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .filter(|(id, _)| id.as_str() != profile_id)
            .map(|(_, session)| session.clone())
            .collect::<Vec<_>>();
        for session in other_sessions {
            session.clear_idle();
        }
    }
}

struct InFlightGuard<'a>(&'a AtomicUsize);

impl<'a> InFlightGuard<'a> {
    fn new(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter)
    }
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy)]
enum ConnectionAdmission {
    Immediate,
    Wait,
}

#[derive(Clone)]
struct ActiveTimeTracker {
    started_at: Instant,
    credential_wait: Arc<Mutex<Duration>>,
}

impl ActiveTimeTracker {
    fn new() -> Self {
        Self {
            started_at: Instant::now(),
            credential_wait: Arc::new(Mutex::new(Duration::ZERO)),
        }
    }

    fn active_elapsed(&self) -> Duration {
        let credential_wait = *self
            .credential_wait
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.started_at.elapsed().saturating_sub(credential_wait)
    }

    fn record_credential_wait(&self, elapsed: Duration) {
        let mut credential_wait = self
            .credential_wait
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *credential_wait = credential_wait
            .checked_add(elapsed)
            .unwrap_or(Duration::MAX);
    }
}

impl ArticleSource for NntpArticleSource {
    fn fetch<'a>(
        &'a self,
        message_id: &'a str,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<DecodedYencPart, ArticleFetchError>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            ensure_usenet_active_time(&self.active_time, self.max_active_seconds)
                .map_err(ArticleFetchError::Failed)?;
            let _in_flight = InFlightGuard::new(&self.in_flight);
            let message_id = message_id.to_string();
            let preferred_profile_id = self
                .preferred_profile_id
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone();
            let result = self
                .fetch_with_failover(&message_id, preferred_profile_id.as_deref())
                .await;
            if let Ok((profile_id, _)) = &result {
                *self
                    .preferred_profile_id
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = Some(profile_id.clone());
            }
            ensure_usenet_active_time(&self.active_time, self.max_active_seconds)
                .map_err(ArticleFetchError::Failed)?;
            result
                .map(|(_, article)| article)
                .map_err(article_fetch_error)
        })
    }

    fn concurrency(&self) -> usize {
        let profiles = self.pool.ordered_profiles_with_preference(None);
        let top = profiles.first().map(|profile| profile.priority);
        profiles
            .iter()
            .filter(|profile| Some(profile.priority) == top)
            .map(|profile| profile.max_connections as usize)
            .sum::<usize>()
            .saturating_mul(self.pipeline_depth.max(1))
            .max(1)
    }
}

impl NntpArticleSource {
    async fn fetch_with_failover(
        &self,
        message_id: &str,
        preferred_profile_id: Option<&str>,
    ) -> Result<(String, DecodedYencPart), NntpError> {
        let mut backoff = self.retry_backoff.iter();
        loop {
            let result = self
                .fetch_from_candidates(message_id, preferred_profile_id)
                .await;
            let Err(NntpError::Io(_) | NntpError::Timeout | NntpError::ServiceUnavailable { .. }) =
                &result
            else {
                return result;
            };
            // A provider that never delivered is more likely down or misconfigured than briefly away
            if self.received.load(Ordering::Relaxed) == 0 {
                return result;
            }
            let Some(&delay) = backoff.next() else {
                return result;
            };
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return Err(NntpError::Cancelled),
                _ = tokio::time::sleep(delay) => {}
            }
        }
    }

    async fn fetch_from_candidates(
        &self,
        message_id: &str,
        preferred_profile_id: Option<&str>,
    ) -> Result<(String, DecodedYencPart), NntpError> {
        let candidates = self
            .pool
            .ordered_profiles_with_preference(preferred_profile_id);
        if candidates.is_empty() {
            return Err(NntpError::InvalidProfile(
                "no enabled Usenet providers".into(),
            ));
        }

        let mut capacity_waiters = Vec::new();
        let mut last_error = None;
        let mut tried = Vec::new();
        for profile in candidates {
            tried.push(profile.id.clone());
            match self
                .fetch_from_profile(profile.clone(), message_id, ConnectionAdmission::Immediate)
                .await
            {
                Ok(part) => {
                    self.pool.mark_success(&profile.id);
                    return Ok((profile.id, part));
                }
                Err(NntpError::CapacityUnavailable) => capacity_waiters.push(profile),
                Err(error) => {
                    let class = error.failover_class();
                    self.pool.mark_failure(&profile.id, &error);
                    if class == super::usenet_transport::FailoverClass::Permanent {
                        return Err(error);
                    }
                    last_error = Some(error);
                }
            }
        }

        for profile in capacity_waiters {
            match self
                .fetch_from_profile(profile.clone(), message_id, ConnectionAdmission::Wait)
                .await
            {
                Ok(part) => {
                    self.pool.mark_success(&profile.id);
                    return Ok((profile.id, part));
                }
                Err(error) => {
                    let class = error.failover_class();
                    self.pool.mark_failure(&profile.id, &error);
                    if class == super::usenet_transport::FailoverClass::Permanent {
                        return Err(error);
                    }
                    last_error = Some(error);
                }
            }
        }

        if matches!(last_error, Some(NntpError::ArticleUnavailable { .. })) {
            for profile in self.pool.cooling_down_profiles() {
                if tried.contains(&profile.id) {
                    continue;
                }
                match self
                    .fetch_from_profile(profile.clone(), message_id, ConnectionAdmission::Wait)
                    .await
                {
                    Ok(part) => {
                        self.pool.mark_success(&profile.id);
                        return Ok((profile.id, part));
                    }
                    Err(NntpError::ArticleUnavailable { .. }) => {}
                    Err(error) => {
                        let class = error.failover_class();
                        self.pool.mark_failure(&profile.id, &error);
                        if class == super::usenet_transport::FailoverClass::Permanent {
                            return Err(error);
                        }
                    }
                }
            }
        }

        Err(last_error.unwrap_or(NntpError::CapacityUnavailable))
    }

    async fn fetch_from_profile(
        &self,
        profile: UsenetProviderProfile,
        message_id: &str,
        admission: ConnectionAdmission,
    ) -> Result<DecodedYencPart, NntpError> {
        let article = self
            .fetch_article_from_profile(profile, message_id, admission)
            .await?;
        tokio::task::spawn_blocking(move || decode_yenc_part(&article))
            .await
            .map_err(|error| NntpError::Io(std::io::Error::other(error)))?
            .map_err(|message| NntpError::ArticleCorrupt { message })
    }

    async fn fetch_article_from_profile(
        &self,
        profile: UsenetProviderProfile,
        message_id: &str,
        admission: ConnectionAdmission,
    ) -> Result<Vec<u8>, NntpError> {
        let session = self.profile_sessions.session_for(&profile.id);
        let depth = self.pipeline_depth.max(1);
        let mut retried_stale_connection = false;
        let mut fresh_only = false;

        loop {
            if self.cancel.is_cancelled() {
                return Err(NntpError::Cancelled);
            }
            let (seq, driver, mut receiver) = session.enqueue(
                message_id,
                fresh_only,
                depth,
                profile.max_connections as usize,
            );
            let reply = match driver {
                NewDriver::None => receiver.await,
                NewDriver::Spare => {
                    self.start_spare(&session, &profile, depth).await;
                    receiver.await
                }
                NewDriver::Required => {
                    let checkout =
                        self.checkout_connection(&session, &profile, admission, fresh_only);
                    let checked_out = match admission {
                        ConnectionAdmission::Immediate => Ok(checkout.await),
                        ConnectionAdmission::Wait => tokio::select! {
                            biased;
                            reply = &mut receiver => Err(reply),
                            connection = checkout => Ok(connection),
                        },
                    };
                    match checked_out {
                        Ok(Ok(None)) => {
                            session.release_driver(0);
                            receiver.await
                        }
                        Ok(Ok(Some((leased, reused)))) => {
                            // Lets the rest of the fetch window queue up before the first grab
                            tokio::task::yield_now().await;
                            spawn_driver(
                                session.clone(),
                                leased,
                                reused,
                                self.dials.clone(),
                                depth,
                            );
                            receiver.await
                        }
                        // A plan may allow fewer connections than configured
                        Ok(Err(
                            error @ (NntpError::ServiceUnavailable { .. }
                            | NntpError::AuthenticationFailed { .. }
                            | NntpError::Io(_)
                            | NntpError::Tls(_)
                            | NntpError::Timeout),
                        )) => {
                            session.release_refused(&error);
                            receiver.await
                        }
                        Ok(Err(error)) => {
                            let withdrawn = session.withdraw(seq);
                            session.release_driver(0);
                            if withdrawn || matches!(error, NntpError::Cancelled) {
                                return Err(error);
                            }
                            receiver.await
                        }
                        Err(reply) => {
                            session.release_driver(0);
                            reply
                        }
                    }
                }
            };
            match reply {
                Ok(ArticleReply::Article(article)) => return Ok(article),
                Ok(ArticleReply::Failed(error)) => return Err(error),
                Ok(ArticleReply::Retry(error)) => {
                    if retried_stale_connection {
                        return Err(error);
                    }
                    retried_stale_connection = true;
                    fresh_only = true;
                }
                Ok(ArticleReply::Requeue) | Err(_) => {}
            }
        }
    }

    async fn start_spare(
        &self,
        session: &Arc<ProfileSession>,
        profile: &UsenetProviderProfile,
        depth: usize,
    ) {
        if let Some(leased) = session.take_idle() {
            tokio::task::yield_now().await;
            spawn_driver(session.clone(), leased, true, self.dials.clone(), depth);
            return;
        }
        let held_off = session.pipeline().held_off();
        if held_off {
            session.release_driver(0);
            return;
        }
        let prepared = async {
            let credentials = self.cached_credentials(session, &profile.id).await?;
            let lease = self
                .acquire_connection_capacity(profile, ConnectionAdmission::Immediate)
                .await?;
            let mut state = session.pipeline();
            if !state.may_dial() {
                return Err(NntpError::CapacityUnavailable);
            }
            Ok((credentials, lease, state.spare_after))
        }
        .await;
        let session = session.clone();
        let profile = profile.clone();
        let proxy = self.proxy.clone();
        let throttle = self.throttle.clone();
        let received = self.received.clone();
        let dials = self.dials.clone();
        // Detached, so an answered article never waits for this login and the login is not thrown away
        tokio::spawn(async move {
            let dialed = match prepared {
                Ok((credentials, lease, hold)) => {
                    let proxy = proxy.as_ref();
                    connect_with_cancel(&profile, credentials, proxy, throttle, received, &dials)
                        .await
                        .map(|connection| (connection, lease, hold))
                }
                Err(error) => Err(error),
            };
            match dialed {
                Ok((connection, _capacity_lease, hold)) => {
                    session.login_accepted(hold);
                    if dials.is_cancelled() {
                        drop((connection, _capacity_lease));
                        session.release_driver(0);
                        return;
                    }
                    let leased = LeasedNntpConnection {
                        connection,
                        _capacity_lease,
                    };
                    spawn_driver(session, leased, false, dials, depth);
                }
                Err(NntpError::Cancelled) => session.release_driver(0),
                Err(error) => session.release_refused(&error),
            }
        });
    }

    async fn checkout_connection(
        &self,
        session: &ProfileSession,
        profile: &UsenetProviderProfile,
        admission: ConnectionAdmission,
        fresh_only: bool,
    ) -> Result<Option<(LeasedNntpConnection, bool)>, NntpError> {
        if !fresh_only {
            if let Some(connection) = session.take_idle() {
                return Ok(Some((connection, true)));
            }
        }
        let credentials = self.cached_credentials(session, &profile.id).await?;
        // The new login can have the slot of a stream this task keeps idle, waiting for another could block on it
        let own_slot = fresh_only
            .then(|| session.take_idle())
            .flatten()
            .map(|idle| idle._capacity_lease);
        let capacity_lease = match own_slot {
            Some(lease) => lease,
            None => match admission {
                ConnectionAdmission::Immediate => {
                    let lease = self.acquire_connection_capacity(profile, admission).await?;
                    if self.in_flight.load(Ordering::Relaxed) <= 1 {
                        self.profile_sessions
                            .discard_connections_except(&profile.id);
                    }
                    lease
                }
                ConnectionAdmission::Wait => {
                    self.profile_sessions
                        .discard_connections_except(&profile.id);
                    let remaining = self.remaining_active_time()?;
                    let acquire =
                        tokio::time::timeout(remaining, self.connection_capacity.acquire(profile));
                    tokio::pin!(acquire);
                    loop {
                        tokio::select! {
                            biased;
                            _ = self.cancel.cancelled() => return Err(NntpError::Cancelled),
                            _ = session.returned.notified(), if !fresh_only => {
                                if let Some(connection) = session.take_idle() {
                                    return Ok(Some((connection, true)));
                                }
                            }
                            lease = &mut acquire => break match lease {
                                Ok(result) => result?,
                                Err(_) => return Err(active_time_limit_error()),
                            },
                        }
                    }
                }
            },
        };
        let hold = {
            let mut state = session.pipeline();
            // Articles that waited for capacity must not each try a login the provider just refused
            if !state.may_dial() && (state.drivers > 1 || state.refused.is_some()) {
                return Ok(None);
            }
            state.spare_after
        };
        let connection = connect_with_cancel(
            profile,
            credentials,
            self.proxy.as_ref(),
            self.throttle.clone(),
            self.received.clone(),
            &self.cancel,
        )
        .await?;
        session.login_accepted(hold);
        let leased = LeasedNntpConnection {
            connection,
            _capacity_lease: capacity_lease,
        };
        Ok(Some((leased, false)))
    }

    async fn cached_credentials(
        &self,
        session: &ProfileSession,
        profile_id: &str,
    ) -> Result<Option<UsenetCredentials>, NntpError> {
        let mut cached = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => return Err(NntpError::Cancelled),
            cached = session.credentials.lock() => cached,
        };
        if let Some(credentials) = &*cached {
            return Ok(credentials.clone());
        }

        let credential_wait_started_at = Instant::now();
        let credentials = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => {
                self.active_time
                    .record_credential_wait(credential_wait_started_at.elapsed());
                return Err(NntpError::Cancelled);
            }
            credentials = self.resolver.resolve(profile_id) => credentials,
        };
        self.active_time
            .record_credential_wait(credential_wait_started_at.elapsed());
        let credentials = credentials.map_err(|error| NntpError::Protocol {
            code: 0,
            message: error,
        })?;
        *cached = Some(credentials.clone());
        Ok(credentials)
    }

    async fn acquire_connection_capacity(
        &self,
        profile: &UsenetProviderProfile,
        admission: ConnectionAdmission,
    ) -> Result<ProviderConnectionLease, NntpError> {
        if self.cancel.is_cancelled() {
            return Err(NntpError::Cancelled);
        }
        match admission {
            ConnectionAdmission::Immediate => self
                .connection_capacity
                .try_acquire(profile)?
                .ok_or(NntpError::CapacityUnavailable),
            ConnectionAdmission::Wait => {
                let remaining = self.remaining_active_time()?;
                tokio::select! {
                    biased;
                    _ = self.cancel.cancelled() => Err(NntpError::Cancelled),
                    lease = tokio::time::timeout(
                        remaining,
                        self.connection_capacity.acquire(profile),
                    ) => match lease {
                        Ok(result) => result,
                        Err(_) => Err(active_time_limit_error()),
                    },
                }
            }
        }
    }

    fn remaining_active_time(&self) -> Result<Duration, NntpError> {
        let limit = Duration::from_secs(self.max_active_seconds);
        limit
            .checked_sub(self.active_time.active_elapsed())
            .ok_or_else(active_time_limit_error)
    }
}

async fn connect_with_cancel(
    profile: &UsenetProviderProfile,
    credentials: Option<UsenetCredentials>,
    proxy: Option<&risuko_http::ProxyConnector>,
    throttle: Throttle,
    received: Arc<AtomicU64>,
    cancel: &CancellationToken,
) -> Result<NntpConnection, NntpError> {
    let mut connection = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(NntpError::Cancelled),
        connection = NntpConnection::connect_with_proxy(profile, credentials, proxy) => connection?,
    };
    connection.set_throttle(throttle);
    connection.set_received_counter(received);
    Ok(connection)
}

struct ConnectedDriverGuard {
    session: Arc<ProfileSession>,
    inflight: usize,
    armed: bool,
}

impl ConnectedDriverGuard {
    fn new(session: Arc<ProfileSession>) -> Self {
        {
            let mut state = session.pipeline();
            state.connected += 1;
            state.refused = None;
        }
        Self {
            session,
            inflight: 0,
            armed: true,
        }
    }

    fn release(mut self, inflight: usize) {
        self.armed = false;
        self.session.release_connected_driver(inflight);
    }

    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for ConnectedDriverGuard {
    fn drop(&mut self) {
        if self.armed {
            self.session.release_connected_driver(self.inflight);
        }
    }
}

fn spawn_driver(
    session: Arc<ProfileSession>,
    leased: LeasedNntpConnection,
    proven: bool,
    cancel: CancellationToken,
    depth: usize,
) {
    let guard = ConnectedDriverGuard::new(session);
    tokio::spawn(async move {
        run_driver(leased, proven, cancel, depth, guard).await;
    });
}

async fn run_driver(
    leased: LeasedNntpConnection,
    mut proven: bool,
    cancel: CancellationToken,
    depth: usize,
    mut guard: ConnectedDriverGuard,
) {
    tokio::task::yield_now().await;
    let mut leased = Some(leased);
    let mut window: VecDeque<QueuedArticle> = VecDeque::new();
    // A reused idle connection may be dead, so it leaves retries alone until it answers
    let mut stale = proven;
    loop {
        if cancel.is_cancelled() {
            break_connection(&mut leased, window, NntpError::Cancelled, proven, guard);
            return;
        }
        let Some(batch) = guard
            .session
            .take_batch(depth, stale, window.len(), &mut leased)
        else {
            guard.disarm();
            return;
        };
        guard.inflight += batch.len();
        let mut fresh = Vec::with_capacity(batch.len());
        for item in batch {
            match canonical_message_id(&item.message_id) {
                Ok(_) => fresh.push(item),
                Err(error) => {
                    guard.session.pipeline().inflight -= 1;
                    guard.inflight -= 1;
                    let _ = item.reply.send(ArticleReply::Failed(error));
                }
            }
        }
        let Some(connection) = leased.as_mut() else {
            return;
        };
        if !fresh.is_empty() {
            let ids = fresh
                .iter()
                .map(|item| item.message_id.clone())
                .collect::<Vec<_>>();
            window.extend(fresh);
            let sent = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(NntpError::Cancelled),
                result = connection.connection.send_article_requests(&ids) => result,
            };
            if let Err(error) = sent {
                break_connection(&mut leased, window, error, proven, guard);
                return;
            }
        }
        if window.is_empty() {
            continue;
        }
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(NntpError::Cancelled),
            article = connection.connection.read_article() => article,
        };
        match result {
            Ok(article) => {
                proven = true;
                stale = false;
                finish_front(&mut window, &mut guard, ArticleReply::Article(article));
            }
            Err(error @ NntpError::ArticleUnavailable { .. }) => {
                proven = true;
                stale = false;
                finish_front(&mut window, &mut guard, ArticleReply::Failed(error));
            }
            Err(error) => {
                break_connection(&mut leased, window, error, proven, guard);
                return;
            }
        }
    }
}

fn finish_front(
    window: &mut VecDeque<QueuedArticle>,
    guard: &mut ConnectedDriverGuard,
    reply: ArticleReply,
) {
    if let Some(item) = window.pop_front() {
        guard.session.pipeline().inflight -= 1;
        guard.inflight -= 1;
        let _ = item.reply.send(reply);
    }
}

fn break_connection(
    leased: &mut Option<LeasedNntpConnection>,
    window: VecDeque<QueuedArticle>,
    error: NntpError,
    proven: bool,
    guard: ConnectedDriverGuard,
) {
    drop(leased.take());
    guard.release(window.len());
    let cancelled = matches!(error, NntpError::Cancelled);
    let mut error = Some(error);
    for item in window {
        let reply = match error.take() {
            Some(error) if cancelled => ArticleReply::Failed(error),
            Some(error) if proven && should_retry_stale_connection(&error) => {
                ArticleReply::Retry(error)
            }
            Some(error) => ArticleReply::Failed(error),
            None if cancelled => ArticleReply::Failed(NntpError::Cancelled),
            None => ArticleReply::Requeue,
        };
        let _ = item.reply.send(reply);
    }
}

fn should_retry_stale_connection(error: &NntpError) -> bool {
    matches!(
        error,
        NntpError::Io(_)
            | NntpError::Timeout
            | NntpError::ServiceUnavailable { code: 400, .. }
            | NntpError::AuthenticationFailed { code: 480, .. }
    )
}

fn ensure_usenet_active_time(
    active_time: &ActiveTimeTracker,
    max_active_seconds: u64,
) -> Result<(), String> {
    if active_time.active_elapsed() >= Duration::from_secs(max_active_seconds) {
        Err("archive limit: Usenet task exceeded the active-time limit".into())
    } else {
        Ok(())
    }
}

fn active_time_limit_error() -> NntpError {
    NntpError::Protocol {
        code: 0,
        message: "archive limit: Usenet task exceeded the active-time limit".into(),
    }
}

fn article_fetch_error(error: NntpError) -> ArticleFetchError {
    match error {
        NntpError::ArticleUnavailable { .. } | NntpError::ArticleCorrupt { .. } => {
            ArticleFetchError::Unavailable(error.to_string())
        }
        _ => ArticleFetchError::Failed(error.to_string()),
    }
}

struct AssembledTaskFile {
    index: usize,
    name: String,
    is_parity: bool,
    report: AssemblyReport,
    _reservation: OutputReservation,
}

struct OutputReservation {
    output: PathBuf,
    _lock_path: PathBuf,
    lock_file: Option<fs::File>,
    was_finished: bool,
}

impl Drop for OutputReservation {
    fn drop(&mut self) {
        // Reopened for articles that could not be fetched
        if self.was_finished && !self.output.exists() {
            let _ = fs::rename(partial_path(&self.output), &self.output);
        }
        drop(self.lock_file.take());
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum UsenetEvent {
    Stage(&'static str),
    Output {
        index: usize,
        path: PathBuf,
        is_finished: bool,
    },
}

type EventSender = tokio::sync::mpsc::UnboundedSender<UsenetEvent>;

fn notify(events: &Option<EventSender>, event: UsenetEvent) {
    if let Some(events) = events {
        let _ = events.send(event);
    }
}

pub fn profiles_from_options(
    options: &Map<String, Value>,
) -> Result<Vec<UsenetProviderProfile>, String> {
    let value = options
        .get("usenet-profiles")
        .or_else(|| options.get("usenetProfiles"))
        .ok_or_else(|| "No Usenet provider profiles configured".to_string())?;
    serde_json::from_value(value.clone())
        .map_err(|error| format!("Invalid Usenet provider profiles: {error}"))
}

pub(crate) async fn run_usenet_download_with_resolver_and_capacity(
    task: &DownloadTask,
    options: &Map<String, Value>,
    completed: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    received: Arc<AtomicU64>,
    cancel: CancellationToken,
    resolver: Arc<dyn UsenetCredentialResolver>,
    connection_capacity: Arc<ProviderConnectionCapacityRegistry>,
    throttle: Throttle,
    events: Option<EventSender>,
) -> Result<UsenetDownloadOutput, UsenetDownloadError> {
    let metadata: &UsenetTaskData = task
        .usenet
        .as_ref()
        .ok_or_else(|| "Usenet task has no manifest metadata".to_string())?;
    let mut profiles = profiles_from_options(options)?;
    if let Some(selected) = metadata.options.profile_id.as_deref() {
        profiles.retain(|profile| profile.id == selected);
        if profiles.is_empty() {
            return Err(format!("Usenet provider profile {selected:?} is unavailable").into());
        }
    }
    let pool = Arc::new(ProviderPool::new(profiles).map_err(|error| error.to_string())?);
    let archive_limits = archive_limits_for_task(metadata, options)?;
    let proxy = super::util::http_proxy_from_options(options)?;
    let make_source = || NntpArticleSource {
        pool: pool.clone(),
        resolver: resolver.clone(),
        connection_capacity: connection_capacity.clone(),
        profile_sessions: ProfileSessionCache::default(),
        in_flight: AtomicUsize::new(0),
        preferred_profile_id: Mutex::new(None),
        active_time: ActiveTimeTracker::new(),
        max_active_seconds: u64::MAX,
        cancel: cancel.clone(),
        proxy: proxy.clone(),
        throttle: throttle.clone(),
        received: received.clone(),
        pipeline_depth: PIPELINE_DEPTH,
        retry_backoff: &RETRY_BACKOFF,
        dials: cancel.child_token(),
    };
    let assembly_limits = YencAssemblyLimits::new(
        archive_limits.max_entry_bytes,
        archive_limits.max_expanded_bytes,
    )?
    .with_expansion_ratio(archive_limits.max_compression_ratio);
    let mut assembly_budget = YencAssemblyBudget::default();
    let destination = PathBuf::from(&task.dir);
    tokio::fs::create_dir_all(&destination)
        .await
        .map_err(|error| format!("create Usenet destination: {error}"))?;
    task_article_bytes(metadata)?;

    let names: Vec<String> = metadata
        .files
        .iter()
        .map(|file| crate::engine::util::safe_filename(&file.name, "download"))
        .collect();
    let roles: Vec<FileRole> = names.iter().map(|name| file_role(name)).collect();
    let mut fetch_now = Vec::new();
    let mut deferred = Vec::new();
    let policy_deferred = deferred_par2_volumes(&names);
    for (index, name) in names.iter().enumerate() {
        if policy_deferred.contains(&index) && !volume_has_local_state(&destination, name).await {
            deferred.push(index);
        } else {
            fetch_now.push(index);
        }
    }
    let file_bytes = |index: usize| -> u64 {
        metadata.files[index]
            .segments
            .iter()
            .fold(0u64, |sum, segment| sum.saturating_add(segment.bytes))
    };
    total.store(
        fetch_now
            .iter()
            .fold(0u64, |sum, index| sum.saturating_add(file_bytes(*index))),
        Ordering::Relaxed,
    );

    let mut assembled: Vec<AssembledTaskFile> = Vec::new();
    let mut promoted_outputs = Vec::new();
    let mut par2_warning = None;
    notify(&events, UsenetEvent::Stage("fetching"));
    let source = make_source();
    for index in fetch_now {
        assembled.push(
            fetch_task_file(
                index,
                &metadata.files[index],
                &destination,
                &source,
                &cancel,
                completed.as_ref(),
                assembly_limits,
                &mut assembly_budget,
                &events,
            )
            .await?,
        );
    }
    drop(source);
    let active_time = ActiveTimeTracker::new();
    let verify_memo = Arc::new(VerifyMemo::default());

    loop {
        let needs_repair = assembled
            .iter()
            .any(|file| !file.is_parity && !file.report.complete);
        let parity_files: Vec<PathBuf> = assembled
            .iter()
            .filter(|file| file.is_parity && file.report.complete)
            .map(|file| file.report.output.clone())
            .collect();
        let data_files: Vec<Par2InputFile> = assembled
            .iter()
            .filter(|file| !file.is_parity)
            .map(|file| Par2InputFile {
                manifest_name: file.name.clone(),
                source_path: file.report.source_path().to_path_buf(),
                output_path: file.report.output.clone(),
                expected_size: file.report.expected_size,
                listed_bytes: file_bytes(file.index),
            })
            .collect();
        let unavailable = assembled
            .iter()
            .filter(|file| !file.report.unavailable_segments.is_empty())
            .map(|file| format!("{}:{:?}", file.name, file.report.unavailable_segments))
            .collect::<Vec<_>>();
        if parity_files.is_empty() {
            if needs_repair {
                let picks = pick_recovery_volumes(&deferred, &roles, 1);
                if !picks.is_empty() {
                    fetch_recovery_volumes(
                        &picks,
                        &mut deferred,
                        &mut assembled,
                        &make_source,
                        metadata,
                        &destination,
                        &cancel,
                        &completed,
                        &total,
                        assembly_limits,
                        &mut assembly_budget,
                        &events,
                    )
                    .await?;
                    continue;
                }
                return Err(format!(
                    "PAR2 repair failed: no complete parity files are available; unavailable segments: {}",
                    unavailable.join(", ")
                )
                .into());
            }
            break;
        }
        if data_files.is_empty() {
            break;
        }
        notify(
            &events,
            UsenetEvent::Stage(if needs_repair {
                "repairing"
            } else {
                "verifying"
            }),
        );
        let request = Par2RepairRequest {
            destination: destination.clone(),
            data_files,
            parity_files,
            required_incomplete_names: assembled
                .iter()
                .filter(|file| !file.is_parity && !file.report.complete)
                .map(|file| file.name.clone())
                .collect::<BTreeSet<_>>(),
            limits: archive_limits,
            active_started_at: Some(Instant::now()),
            active_elapsed_before_repair: Some(active_time.active_elapsed()),
        };
        let repair_cancel = cancel.child_token();
        let repair_cancel_for_worker = repair_cancel.clone();
        let memo = verify_memo.clone();
        let mut repair_task = tokio::task::spawn_blocking(move || {
            verify_or_repair_with_cancel(&request, &memo, Some(&repair_cancel_for_worker))
        });
        let remaining = Duration::from_secs(archive_limits.max_active_seconds)
            .checked_sub(active_time.active_elapsed())
            .ok_or_else(|| {
                "archive limit: Usenet task exceeded the active-time limit".to_string()
            })?;
        let outcome = tokio::select! {
            _ = cancel.cancelled() => {
                repair_cancel.cancel();
                let _ = (&mut repair_task).await;
                Err(String::from("Download cancelled"))
            }
            result = tokio::time::timeout(remaining, &mut repair_task) => {
                match result {
                    Ok(joined) => {
                        joined.map_err(|error| format!("PAR2 repair worker failed: {error}"))
                    }
                    Err(_) => {
                        repair_cancel.cancel();
                        let _ = (&mut repair_task).await;
                        Err(String::from(
                            "archive limit: Usenet task exceeded the active-time limit",
                        ))
                    }
                }
            }
        };
        let promoted = verify_memo.take_promoted();
        let persist_result = if promoted.is_empty() {
            Ok(())
        } else {
            let (persisted, result) = persist_par2_repair_state(&assembled, &promoted).await;
            for file in &assembled {
                if persisted.contains(&file.report.output) {
                    notify(
                        &events,
                        UsenetEvent::Output {
                            index: file.index,
                            path: file.report.output.clone(),
                            is_finished: true,
                        },
                    );
                }
            }
            result
        };
        let repair = match outcome {
            Ok(Ok(repair)) => repair,
            Ok(Err(Par2Error::InsufficientRecovery { needed, available }))
                if !deferred.is_empty() =>
            {
                persist_result?;
                let picks =
                    pick_recovery_volumes(&deferred, &roles, needed.saturating_sub(available));
                if picks.is_empty() {
                    return Err(UsenetDownloadError::from_par2_error(
                        Par2Error::InsufficientRecovery { needed, available },
                        &unavailable,
                    ));
                }
                fetch_recovery_volumes(
                    &picks,
                    &mut deferred,
                    &mut assembled,
                    &make_source,
                    metadata,
                    &destination,
                    &cancel,
                    &completed,
                    &total,
                    assembly_limits,
                    &mut assembly_budget,
                    &events,
                )
                .await?;
                continue;
            }
            Ok(Err(Par2Error::UnusableNames(reason))) if !needs_repair => {
                persist_result?;
                tracing::warn!("PAR2 verification skipped: {reason}");
                par2_warning = Some(WARNING_PAR2_UNVERIFIED);
                break;
            }
            Ok(Err(error)) => {
                if let Err(persist_error) = persist_result {
                    tracing::warn!(%persist_error, "failed to persist partial PAR2 repair state");
                }
                return Err(UsenetDownloadError::from_par2_error(error, &unavailable));
            }
            Err(error) => {
                if let Err(persist_error) = persist_result {
                    tracing::warn!(%persist_error, "failed to persist partial PAR2 repair state");
                }
                return Err(error.into());
            }
        };
        persist_result?;
        promoted_outputs = repair.promoted_outputs.clone();
        let unrepaired = assembled
            .iter()
            .filter(|file| {
                !file.is_parity
                    && !file.report.complete
                    && !repair.promoted_outputs.contains(&file.report.output)
            })
            .map(|file| file.name.as_str())
            .collect::<Vec<_>>();
        if !unrepaired.is_empty() {
            return Err(format!(
                "PAR2 repair failed: no recovery set covers incomplete files {}; unavailable segments: {}",
                unrepaired.join(", "),
                unavailable.join(", ")
            )
            .into());
        }
        break;
    }
    ensure_usenet_active_time(&active_time, archive_limits.max_active_seconds)?;
    completed.store(total.load(Ordering::Relaxed), Ordering::Relaxed);
    let par2_inputs = if par2_warning.is_some() {
        Vec::new()
    } else {
        cleanup_inputs(&assembled, &promoted_outputs)
    };
    let cleanup_warning = run_cleanup(cleanup_mode_for_task(metadata, options), &par2_inputs);
    let warning = par2_warning.or(cleanup_warning);
    notify(&events, UsenetEvent::Stage("complete"));
    Ok(UsenetDownloadOutput {
        path: assembled
            .first()
            .map(|file| file.report.output.clone())
            .unwrap_or_else(|| destination.clone()),
        outputs: assembled
            .iter()
            .map(|file| (file.index, file.report.output.clone()))
            .collect(),
        warning,
    })
}

fn run_cleanup(mode: CleanupMode, par2_inputs: &[PathBuf]) -> Option<&'static str> {
    match cleanup_after_success(mode, true, par2_inputs) {
        Ok(()) => None,
        Err(error) => {
            tracing::warn!(
                mode = ?mode,
                %error,
                "Usenet cleanup after verified success was incomplete"
            );
            Some(WARNING_CLEANUP_INCOMPLETE)
        }
    }
}

fn volume_blocks(role: FileRole) -> Option<u32> {
    match role {
        FileRole::Par2Volume { blocks } => blocks,
        _ => None,
    }
}

async fn volume_has_local_state(destination: &Path, name: &str) -> bool {
    let output = destination.join(name);
    for path in [resume_sidecar_path(&output), partial_path(&output), output] {
        if tokio::fs::try_exists(&path).await.unwrap_or(false) {
            return true;
        }
    }
    false
}

fn pick_recovery_volumes(deferred: &[usize], roles: &[FileRole], blocks_needed: u32) -> Vec<usize> {
    let mut counted: Vec<(usize, u32)> = Vec::new();
    let mut uncounted: Vec<usize> = Vec::new();
    for &index in deferred {
        match volume_blocks(roles[index]) {
            Some(blocks) => counted.push((index, blocks)),
            None => uncounted.push(index),
        }
    }
    let mut picks = Vec::new();
    let mut remaining = blocks_needed.max(1);
    while remaining > 0 && !counted.is_empty() {
        let covering = counted
            .iter()
            .enumerate()
            .filter(|(_, (_, blocks))| *blocks >= remaining)
            .min_by_key(|(_, (index, blocks))| (*blocks, *index))
            .map(|(position, _)| position);
        let position = covering.unwrap_or_else(|| {
            counted
                .iter()
                .enumerate()
                .max_by_key(|(_, (index, blocks))| (*blocks, std::cmp::Reverse(*index)))
                .map(|(position, _)| position)
                .unwrap_or(0)
        });
        let (index, blocks) = counted.remove(position);
        picks.push(index);
        remaining = remaining.saturating_sub(blocks);
    }
    if remaining > 0 {
        picks.extend(uncounted);
    }
    picks
}

#[allow(clippy::too_many_arguments)]
async fn fetch_recovery_volumes(
    picks: &[usize],
    deferred: &mut Vec<usize>,
    assembled: &mut Vec<AssembledTaskFile>,
    make_source: &impl Fn() -> NntpArticleSource,
    metadata: &UsenetTaskData,
    destination: &Path,
    cancel: &CancellationToken,
    completed: &AtomicU64,
    total: &AtomicU64,
    limits: YencAssemblyLimits,
    budget: &mut YencAssemblyBudget,
    events: &Option<EventSender>,
) -> Result<(), UsenetDownloadError> {
    let source = make_source();
    for &index in picks {
        let file = &metadata.files[index];
        let bytes = file
            .segments
            .iter()
            .fold(0u64, |sum, segment| sum.saturating_add(segment.bytes));
        total.fetch_add(bytes, Ordering::Relaxed);
        deferred.retain(|pending| *pending != index);
        assembled.push(
            fetch_task_file(
                index,
                file,
                destination,
                &source,
                cancel,
                completed,
                limits,
                budget,
                events,
            )
            .await?,
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn fetch_task_file(
    index: usize,
    file: &UsenetTaskFile,
    destination: &Path,
    source: &NntpArticleSource,
    cancel: &CancellationToken,
    completed: &AtomicU64,
    limits: YencAssemblyLimits,
    budget: &mut YencAssemblyBudget,
    events: &Option<EventSender>,
) -> Result<AssembledTaskFile, UsenetDownloadError> {
    if cancel.is_cancelled() {
        return Err("Download cancelled".to_string().into());
    }
    let name = crate::engine::util::safe_filename(&file.name, "download");
    let segments: Vec<NzbSegment> = file
        .segments
        .iter()
        .map(|segment| NzbSegment {
            number: segment.number,
            bytes: segment.bytes,
            message_id: segment.message_id.clone(),
        })
        .collect();
    let mut reservation = reserve_output_path(destination, &name, &segments).await?;
    let output = reservation.output.clone();
    let part = partial_path(&output);
    reservation.was_finished = tokio::fs::metadata(&output).await.is_ok()
        && !tokio::fs::try_exists(&part).await.unwrap_or(true);
    let output_event = |is_finished| UsenetEvent::Output {
        index,
        path: output.clone(),
        is_finished,
    };
    if !reservation.was_finished {
        notify(events, output_event(false));
    }
    let local_before = completed.load(Ordering::Relaxed);
    notify(events, UsenetEvent::Stage("assembling"));
    let report = match assemble_file_with_report_with_limits_at_offset(
        &output,
        &segments,
        source,
        cancel,
        Some(completed),
        local_before,
        limits,
        budget,
    )
    .await
    {
        Ok(report) => report,
        Err(error) => {
            if reservation.was_finished {
                notify(events, output_event(false));
            }
            return Err(error.into());
        }
    };
    if report.complete {
        notify(events, output_event(true));
    } else if reservation.was_finished {
        notify(events, output_event(false));
    }
    Ok(AssembledTaskFile {
        index,
        is_parity: is_par2_name(&name),
        name,
        report,
        _reservation: reservation,
    })
}

fn cleanup_mode_for_task(metadata: &UsenetTaskData, options: &Map<String, Value>) -> CleanupMode {
    let configured = metadata
        .options
        .cleanup_mode
        .as_deref()
        .or_else(|| options.get("usenet-cleanup-mode").and_then(Value::as_str));
    CleanupMode::from_setting(configured)
}

fn cleanup_inputs(assembled: &[AssembledTaskFile], promoted_outputs: &[PathBuf]) -> Vec<PathBuf> {
    let mut par2_inputs = Vec::new();
    for file in assembled {
        let verified_complete = file.report.complete
            || promoted_outputs
                .iter()
                .any(|output| output == &file.report.output);
        if !verified_complete || !file.is_parity {
            continue;
        }
        for path in [&file.report.output, &file.report.part_path] {
            if !par2_inputs.iter().any(|existing| existing == path) {
                par2_inputs.push(path.clone());
            }
        }
    }
    par2_inputs
}

fn is_par2_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("par2"))
}

fn task_article_bytes(metadata: &UsenetTaskData) -> Result<u64, String> {
    metadata
        .files
        .iter()
        .flat_map(|file| file.segments.iter())
        .try_fold(0u64, |total, segment| {
            total
                .checked_add(segment.bytes)
                .ok_or_else(|| "NZB article byte count overflowed".to_string())
        })
}

fn archive_limits_for_task(
    metadata: &UsenetTaskData,
    options: &Map<String, Value>,
) -> Result<crate::engine::archive_safety::ArchiveLimits, String> {
    let defaults = platform_limits();
    let value = metadata
        .options
        .archive_limits
        .as_ref()
        .or_else(|| options.get("usenet-archive-limits"));
    let Some(value) = value else {
        return Ok(defaults);
    };
    crate::engine::archive_safety::validate_limits_override_value(defaults, value)
        .map_err(|error| format!("Invalid Usenet archive limits: {error:?}"))
}

async fn reserve_output_path(
    destination: &Path,
    name: &str,
    segments: &[NzbSegment],
) -> Result<OutputReservation, String> {
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .and_then(|v| v.to_str())
        .unwrap_or("download");
    let extension = path.extension().and_then(|v| v.to_str());
    for index in 0..10_000u32 {
        let candidate = if index == 0 {
            destination.join(name)
        } else {
            let renamed = match extension {
                Some(extension) => format!("{stem} ({index}).{extension}"),
                None => format!("{stem} ({index})"),
            };
            destination.join(renamed)
        };
        let is_resume = resume_sidecar_matches(&candidate, segments).await?;
        if is_resume || output_slot_is_available(&candidate).await? {
            if let Some(reservation) = try_reserve_output(&candidate).await? {
                if resume_sidecar_matches(&candidate, segments).await?
                    || output_slot_is_available(&candidate).await?
                {
                    return Ok(reservation);
                }
            }
        }
    }
    for _ in 0..100 {
        let candidate = destination.join(format!(
            "{name}.{}",
            risuko_util::format_uuid_v4_simple(rand::random())
        ));
        if output_slot_is_available(&candidate).await? {
            if let Some(reservation) = try_reserve_output(&candidate).await? {
                if output_slot_is_available(&candidate).await? {
                    return Ok(reservation);
                }
            }
        }
    }
    Err(format!(
        "could not allocate a Usenet output path for {name:?}"
    ))
}

async fn try_reserve_output(output: &Path) -> Result<Option<OutputReservation>, String> {
    let output = output.to_path_buf();
    let lock_path = output_lock_path(&output)?;
    tokio::task::spawn_blocking(move || {
        let lock_directory = lock_path.parent().ok_or_else(|| {
            format!(
                "Usenet output lock path has no parent: {}",
                lock_path.display()
            )
        })?;
        fs::create_dir_all(lock_directory).map_err(|error| {
            format!(
                "create Usenet output lock directory {}: {error}",
                lock_directory.display()
            )
        })?;
        let lock_file = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|error| format!("open Usenet output lock {}: {error}", lock_path.display()))?;
        match lock_file.try_lock() {
            Ok(()) => Ok(Some(OutputReservation {
                output,
                _lock_path: lock_path,
                lock_file: Some(lock_file),
                was_finished: false,
            })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(format!(
                "lock Usenet output {}: {error}",
                lock_path.display()
            )),
        }
    })
    .await
    .map_err(|error| format!("reserve Usenet output: {error}"))?
}

fn output_lock_path(output: &Path) -> Result<PathBuf, String> {
    let parent = output
        .parent()
        .ok_or_else(|| format!("Usenet output has no parent: {}", output.display()))?;
    let name = output
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("Usenet output has no valid filename: {}", output.display()))?;
    let mut hasher = Sha256::new();
    hasher.update(name.to_lowercase().as_bytes());
    Ok(parent
        .join(".risuko-usenet-locks")
        .join(format!("{}.lock", hex::encode(hasher.finalize()))))
}

async fn output_slot_is_available(output: &Path) -> Result<bool, String> {
    for path in [output.to_path_buf(), partial_path(output)] {
        match tokio::fs::symlink_metadata(&path).await {
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("inspect Usenet output {}: {error}", path.display())),
        }
    }

    let sidecar_path = resume_sidecar_path(output);
    match tokio::fs::symlink_metadata(&sidecar_path).await {
        Ok(metadata) => {
            if !metadata.file_type().is_file() {
                return Ok(false);
            }
            match tokio::fs::read(&sidecar_path).await {
                Ok(bytes) if serde_json::from_slice::<ResumeSidecar>(&bytes).is_err() => Ok(true),
                Ok(_) => Ok(false),
                Err(error) => Err(format!(
                    "read Usenet resume metadata {}: {error}",
                    sidecar_path.display()
                )),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(format!(
            "inspect Usenet resume metadata {}: {error}",
            sidecar_path.display()
        )),
    }
}

async fn persist_par2_repair_state(
    assembled: &[AssembledTaskFile],
    promoted_outputs: &[PathBuf],
) -> (Vec<PathBuf>, Result<(), String>) {
    let mut persisted = Vec::new();
    let mut result = Ok(());
    for (index, output) in promoted_outputs.iter().enumerate() {
        let Some(file) = assembled.iter().find(|file| &file.report.output == output) else {
            continue;
        };
        if let Err(error) = mark_par2_repaired(&file.report).await {
            for output in &promoted_outputs[index..] {
                if let Some(unmarked) = assembled.iter().find(|file| &file.report.output == output)
                {
                    if !unmarked.report.complete {
                        let _ = tokio::fs::remove_file(&unmarked.report.output).await;
                    }
                }
            }
            result = Err(format!("persist PAR2 repair resume metadata: {error}"));
            break;
        }
        persisted.push(output.clone());
    }

    for output in &persisted {
        let Some(file) = assembled.iter().find(|file| &file.report.output == output) else {
            continue;
        };
        if !file.report.complete && file.report.part_path != file.report.output {
            if let Err(error) = tokio::fs::remove_file(&file.report.part_path).await {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(
                        path = %file.report.part_path.display(),
                        %error,
                        "repaired Usenet part retained because cleanup failed"
                    );
                }
            }
        }
    }
    (persisted, result)
}

#[cfg(test)]
mod tests {
    #[test]
    fn idle_disconnect_errors_trigger_a_fresh_connection() {
        assert!(should_retry_stale_connection(
            &NntpError::ServiceUnavailable {
                code: 400,
                message: "timeout".into(),
            }
        ));
        assert!(should_retry_stale_connection(
            &NntpError::AuthenticationFailed {
                code: 480,
                message: "auth".into(),
            }
        ));
        assert!(!should_retry_stale_connection(
            &NntpError::AuthenticationFailed {
                code: 481,
                message: "bad".into(),
            }
        ));
    }

    use super::*;
    use crate::engine::task::{UsenetTaskFile, UsenetTaskSegment};
    use crate::engine::usenet_pipeline::{manifest_sha256, ResumeSegment, ResumeSidecar};
    use sha2::{Digest, Sha256};
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::timeout;

    const TEST_YENC_ARTICLE: &[u8] = b"=ybegin line=128 size=1 name=x\r\nk\r\n=yend size=1\r\n";

    struct RecordingResolver {
        credentials: HashMap<String, UsenetCredentials>,
        calls: Mutex<Vec<String>>,
    }

    impl RecordingResolver {
        fn calls_for(&self, profile_id: &str) -> usize {
            self.calls
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .iter()
                .filter(|id| id.as_str() == profile_id)
                .count()
        }
    }

    async fn wait_for_resolver_calls(
        resolver: &RecordingResolver,
        profile_id: &str,
        expected: usize,
    ) {
        timeout(Duration::from_secs(3), async {
            loop {
                if resolver.calls_for(profile_id) >= expected {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("fake resolver did not receive the expected call");
    }

    impl UsenetCredentialResolver for RecordingResolver {
        fn resolve<'a>(&'a self, profile_id: &'a str) -> crate::engine::usenet::ResolveFuture<'a> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(profile_id.to_string());
                Ok(self.credentials.get(profile_id).cloned())
            })
        }
    }

    fn profile(id: &str, port: u16, priority: i32) -> UsenetProviderProfile {
        UsenetProviderProfile {
            id: id.into(),
            name: id.into(),
            host: "127.0.0.1".into(),
            port,
            security_mode: "plain".into(),
            enabled: true,
            priority,
            max_connections: 1,
            allow_plain: true,
            deleted_at: None,
            updated_at: None,
        }
    }

    fn source_for_test(
        profiles: Vec<UsenetProviderProfile>,
        resolver: Arc<dyn UsenetCredentialResolver>,
    ) -> NntpArticleSource {
        source_for_test_with_capacity(
            profiles,
            resolver,
            Arc::new(ProviderConnectionCapacityRegistry::default()),
        )
    }

    fn source_for_test_with_capacity(
        profiles: Vec<UsenetProviderProfile>,
        resolver: Arc<dyn UsenetCredentialResolver>,
        connection_capacity: Arc<ProviderConnectionCapacityRegistry>,
    ) -> NntpArticleSource {
        let cancel = CancellationToken::new();
        let dials = cancel.child_token();
        NntpArticleSource {
            pool: Arc::new(ProviderPool::new(profiles).unwrap()),
            resolver,
            connection_capacity,
            profile_sessions: ProfileSessionCache::default(),
            in_flight: AtomicUsize::new(0),
            preferred_profile_id: Mutex::new(None),
            active_time: ActiveTimeTracker::new(),
            max_active_seconds: 60,
            cancel,
            proxy: None,
            throttle: Throttle::unlimited(),
            received: Arc::new(AtomicU64::new(0)),
            pipeline_depth: PIPELINE_DEPTH,
            retry_backoff: &[],
            dials,
        }
    }

    async fn read_command(reader: &mut BufReader<TcpStream>) -> String {
        let mut line = String::new();
        let read = reader.read_line(&mut line).await.unwrap();
        assert_ne!(read, 0, "client closed the fake NNTP connection early");
        line.trim_end_matches(['\r', '\n']).to_string()
    }

    async fn greet_and_authenticate(
        reader: &mut BufReader<TcpStream>,
        username: &str,
        password: &str,
    ) {
        reader
            .get_mut()
            .write_all(b"200 fake NNTP server ready\r\n")
            .await
            .unwrap();
        assert_eq!(
            read_command(reader).await,
            format!("AUTHINFO USER {username}")
        );
        reader
            .get_mut()
            .write_all(b"381 password required\r\n")
            .await
            .unwrap();
        assert_eq!(
            read_command(reader).await,
            format!("AUTHINFO PASS {password}")
        );
        reader
            .get_mut()
            .write_all(b"281 authenticated\r\n")
            .await
            .unwrap();
    }

    async fn write_test_article(reader: &mut BufReader<TcpStream>) {
        reader
            .get_mut()
            .write_all(b"220 article follows\r\n")
            .await
            .unwrap();
        reader.get_mut().write_all(TEST_YENC_ARTICLE).await.unwrap();
        reader.get_mut().write_all(b".\r\n").await.unwrap();
    }

    fn credentials(username: &str, password: &str) -> UsenetCredentials {
        UsenetCredentials {
            username: Some(username.into()),
            password: Some(password.into()),
        }
    }

    #[tokio::test]
    async fn reuses_authenticated_connection_and_credentials() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_by_server = accepted.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            accepted_by_server.fetch_add(1, Ordering::Relaxed);
            let mut reader = BufReader::new(stream);
            greet_and_authenticate(&mut reader, "alice", "secret").await;
            for message_id in ["one@example", "two@example"] {
                assert_eq!(
                    read_command(&mut reader).await,
                    format!("ARTICLE <{message_id}>")
                );
                write_test_article(&mut reader).await;
            }
        });
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::from([("primary".into(), credentials("alice", "secret"))]),
            calls: Mutex::new(Vec::new()),
        });
        let source = source_for_test(vec![profile("primary", port, 0)], resolver.clone());

        timeout(Duration::from_secs(3), async {
            assert_eq!(source.fetch("one@example").await.unwrap().data, b"A");
            assert_eq!(source.fetch("two@example").await.unwrap().data, b"A");
            server.await.unwrap();
        })
        .await
        .expect("fake NNTP reuse test timed out");

        assert_eq!(accepted.load(Ordering::Relaxed), 1);
        assert_eq!(resolver.calls_for("primary"), 1);
    }

    #[tokio::test]
    async fn equal_priority_profiles_keep_the_warm_stream() {
        let primary = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let primary_port = primary.local_addr().unwrap().port();
        let secondary = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let secondary_port = secondary.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_by_server = accepted.clone();
        let primary_server = tokio::spawn(async move {
            let (stream, _) = primary.accept().await.unwrap();
            accepted_by_server.fetch_add(1, Ordering::Relaxed);
            let mut reader = BufReader::new(stream);
            greet_and_authenticate(&mut reader, "alice", "secret").await;
            for message_id in ["one@example", "two@example"] {
                assert_eq!(
                    read_command(&mut reader).await,
                    format!("ARTICLE <{message_id}>")
                );
                write_test_article(&mut reader).await;
            }
        });
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::from([
                ("primary".into(), credentials("alice", "secret")),
                ("secondary".into(), credentials("bob", "secret")),
            ]),
            calls: Mutex::new(Vec::new()),
        });
        let source = source_for_test(
            vec![
                profile("primary", primary_port, 0),
                profile("secondary", secondary_port, 0),
            ],
            resolver.clone(),
        );

        timeout(Duration::from_secs(3), async {
            assert_eq!(source.fetch("one@example").await.unwrap().data, b"A");
            assert_eq!(source.fetch("two@example").await.unwrap().data, b"A");
            primary_server.await.unwrap();
        })
        .await
        .expect("equal-priority profiles did not keep the warm stream");

        assert_eq!(accepted.load(Ordering::Relaxed), 1);
        assert_eq!(resolver.calls_for("primary"), 1);
        assert_eq!(resolver.calls_for("secondary"), 0);
        assert!(
            timeout(Duration::from_millis(100), secondary.accept())
                .await
                .is_err(),
            "the equal-priority fallback was connected despite a healthy warm stream"
        );
    }

    #[tokio::test]
    async fn switching_profiles_releases_the_old_capacity_lease() {
        let first = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let first_port = first.local_addr().unwrap().port();
        let second = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let second_port = second.local_addr().unwrap().port();
        let first_server = tokio::spawn(async move {
            let (unavailable, _) = first.accept().await.unwrap();
            let mut unavailable_reader = BufReader::new(unavailable);
            greet_and_authenticate(&mut unavailable_reader, "alice", "first-secret").await;
            assert_eq!(
                read_command(&mut unavailable_reader).await,
                "ARTICLE <missing@example>"
            );
            unavailable_reader
                .get_mut()
                .write_all(b"430 article unavailable\r\n")
                .await
                .unwrap();

            let (available, _) = first.accept().await.unwrap();
            let mut available_reader = BufReader::new(available);
            greet_and_authenticate(&mut available_reader, "alice", "first-secret").await;
            assert_eq!(
                read_command(&mut available_reader).await,
                "ARTICLE <other@example>"
            );
            write_test_article(&mut available_reader).await;
        });
        let second_server = tokio::spawn(async move {
            let (stream, _) = second.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            greet_and_authenticate(&mut reader, "bob", "second-secret").await;
            assert_eq!(read_command(&mut reader).await, "ARTICLE <missing@example>");
            write_test_article(&mut reader).await;
        });
        let registry = Arc::new(ProviderConnectionCapacityRegistry::default());
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::from([
                ("first".into(), credentials("alice", "first-secret")),
                ("second".into(), credentials("bob", "second-secret")),
            ]),
            calls: Mutex::new(Vec::new()),
        });
        let fallback_source = source_for_test_with_capacity(
            vec![
                profile("first", first_port, 0),
                profile("second", second_port, 1),
            ],
            resolver.clone(),
            registry.clone(),
        );

        assert_eq!(
            fallback_source.fetch("missing@example").await.unwrap().data,
            b"A"
        );

        let waiting_source = source_for_test_with_capacity(
            vec![profile("first", first_port, 0)],
            resolver,
            registry,
        );
        assert_eq!(
            timeout(
                Duration::from_secs(3),
                waiting_source.fetch("other@example")
            )
            .await
            .expect("fallback retained the previous provider capacity lease")
            .unwrap()
            .data,
            b"A"
        );
        first_server.await.unwrap();
        second_server.await.unwrap();
    }

    #[tokio::test]
    async fn cancellation_during_connection_releases_the_capacity_lease() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (first_connected_tx, first_connected_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (stalled, _) = listener.accept().await.unwrap();
            let _stalled_reader = BufReader::new(stalled);
            first_connected_tx.send(()).unwrap();

            let (healthy, _) = listener.accept().await.unwrap();
            let mut healthy_reader = BufReader::new(healthy);
            greet_and_authenticate(&mut healthy_reader, "alice", "secret").await;
            assert_eq!(
                read_command(&mut healthy_reader).await,
                "ARTICLE <second@example>"
            );
            write_test_article(&mut healthy_reader).await;
        });
        let registry = Arc::new(ProviderConnectionCapacityRegistry::default());
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::from([("primary".into(), credentials("alice", "secret"))]),
            calls: Mutex::new(Vec::new()),
        });
        let stalled_source = Arc::new(source_for_test_with_capacity(
            vec![profile("primary", port, 0)],
            resolver.clone(),
            registry.clone(),
        ));
        let cancel = stalled_source.cancel.clone();
        let source_for_fetch = stalled_source.clone();
        let stalled_fetch =
            tokio::spawn(async move { source_for_fetch.fetch("first@example").await });

        first_connected_rx.await.unwrap();
        cancel.cancel();
        let error = timeout(Duration::from_secs(3), stalled_fetch)
            .await
            .expect("cancelled connection stayed blocked")
            .unwrap()
            .unwrap_err();
        assert!(matches!(
            error,
            ArticleFetchError::Failed(message) if message.contains("Download cancelled")
        ));

        let healthy_source =
            source_for_test_with_capacity(vec![profile("primary", port, 0)], resolver, registry);
        assert_eq!(
            timeout(
                Duration::from_secs(3),
                healthy_source.fetch("second@example")
            )
            .await
            .expect("cancelled connection retained the capacity lease")
            .unwrap()
            .data,
            b"A"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn cancellation_during_article_releases_the_capacity_lease() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (article_requested_tx, article_requested_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (stalled, _) = listener.accept().await.unwrap();
            let mut stalled_reader = BufReader::new(stalled);
            greet_and_authenticate(&mut stalled_reader, "alice", "secret").await;
            assert_eq!(
                read_command(&mut stalled_reader).await,
                "ARTICLE <first@example>"
            );
            article_requested_tx.send(()).unwrap();

            let (healthy, _) = listener.accept().await.unwrap();
            let mut healthy_reader = BufReader::new(healthy);
            greet_and_authenticate(&mut healthy_reader, "alice", "secret").await;
            assert_eq!(
                read_command(&mut healthy_reader).await,
                "ARTICLE <second@example>"
            );
            write_test_article(&mut healthy_reader).await;
        });
        let registry = Arc::new(ProviderConnectionCapacityRegistry::default());
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::from([("primary".into(), credentials("alice", "secret"))]),
            calls: Mutex::new(Vec::new()),
        });
        let stalled_source = Arc::new(source_for_test_with_capacity(
            vec![profile("primary", port, 0)],
            resolver.clone(),
            registry.clone(),
        ));
        let cancel = stalled_source.cancel.clone();
        let source_for_fetch = stalled_source.clone();
        let stalled_fetch =
            tokio::spawn(async move { source_for_fetch.fetch("first@example").await });

        article_requested_rx.await.unwrap();
        cancel.cancel();
        let error = timeout(Duration::from_secs(3), stalled_fetch)
            .await
            .expect("cancelled article read stayed blocked")
            .unwrap()
            .unwrap_err();
        assert!(matches!(
            error,
            ArticleFetchError::Failed(message) if message.contains("Download cancelled")
        ));

        let healthy_source =
            source_for_test_with_capacity(vec![profile("primary", port, 0)], resolver, registry);
        assert_eq!(
            timeout(
                Duration::from_secs(3),
                healthy_source.fetch("second@example")
            )
            .await
            .expect("cancelled article retained the capacity lease")
            .unwrap()
            .data,
            b"A"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn reconnects_closed_session_without_reresolving_credentials() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_by_server = accepted.clone();
        let server = tokio::spawn(async move {
            for message_id in ["one@example", "two@example"] {
                let (stream, _) = listener.accept().await.unwrap();
                accepted_by_server.fetch_add(1, Ordering::Relaxed);
                let mut reader = BufReader::new(stream);
                greet_and_authenticate(&mut reader, "alice", "secret").await;
                assert_eq!(
                    read_command(&mut reader).await,
                    format!("ARTICLE <{message_id}>")
                );
                write_test_article(&mut reader).await;
            }
        });
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::from([("primary".into(), credentials("alice", "secret"))]),
            calls: Mutex::new(Vec::new()),
        });
        let source = source_for_test(vec![profile("primary", port, 0)], resolver.clone());

        timeout(Duration::from_secs(3), async {
            assert_eq!(source.fetch("one@example").await.unwrap().data, b"A");
            assert_eq!(source.fetch("two@example").await.unwrap().data, b"A");
            server.await.unwrap();
        })
        .await
        .expect("fake NNTP reconnect test timed out");

        assert_eq!(accepted.load(Ordering::Relaxed), 2);
        assert_eq!(resolver.calls_for("primary"), 1);
    }

    #[tokio::test]
    async fn unavailable_and_corrupt_articles_keep_the_authenticated_stream() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_by_server = accepted.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            accepted_by_server.fetch_add(1, Ordering::Relaxed);
            let mut reader = BufReader::new(stream);
            greet_and_authenticate(&mut reader, "alice", "secret").await;

            assert_eq!(read_command(&mut reader).await, "ARTICLE <missing@example>");
            reader
                .get_mut()
                .write_all(b"430 article unavailable\r\n")
                .await
                .unwrap();

            assert_eq!(read_command(&mut reader).await, "ARTICLE <corrupt@example>");
            reader
                .get_mut()
                .write_all(b"220 article follows\r\nnot yEnc\r\n.\r\n")
                .await
                .unwrap();

            assert_eq!(read_command(&mut reader).await, "ARTICLE <good@example>");
            write_test_article(&mut reader).await;
        });
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::from([("primary".into(), credentials("alice", "secret"))]),
            calls: Mutex::new(Vec::new()),
        });
        let source = source_for_test(vec![profile("primary", port, 0)], resolver.clone());

        timeout(Duration::from_secs(3), async {
            assert!(matches!(
                source.fetch("missing@example").await,
                Err(ArticleFetchError::Unavailable(_))
            ));
            assert!(matches!(
                source.fetch("corrupt@example").await,
                Err(ArticleFetchError::Unavailable(_))
            ));
            assert_eq!(source.fetch("good@example").await.unwrap().data, b"A");
            server.await.unwrap();
        })
        .await
        .expect("fake NNTP error-reuse test timed out");

        assert_eq!(accepted.load(Ordering::Relaxed), 1);
        assert_eq!(resolver.calls_for("primary"), 1);
    }

    #[tokio::test]
    async fn retained_streams_share_provider_capacity_across_tasks() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (second_accepted_tx, mut second_accepted_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (first, _) = listener.accept().await.unwrap();
            let mut first_reader = BufReader::new(first);
            greet_and_authenticate(&mut first_reader, "alice", "secret").await;
            assert_eq!(
                read_command(&mut first_reader).await,
                "ARTICLE <one@example>"
            );
            write_test_article(&mut first_reader).await;

            let (second, _) = listener.accept().await.unwrap();
            second_accepted_tx.send(()).unwrap();
            let mut second_reader = BufReader::new(second);
            greet_and_authenticate(&mut second_reader, "alice", "secret").await;
            assert_eq!(
                read_command(&mut second_reader).await,
                "ARTICLE <two@example>"
            );
            write_test_article(&mut second_reader).await;
        });
        let registry = Arc::new(ProviderConnectionCapacityRegistry::default());
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::from([("primary".into(), credentials("alice", "secret"))]),
            calls: Mutex::new(Vec::new()),
        });
        let primary = profile("primary", port, 0);
        let source_a = source_for_test_with_capacity(
            vec![primary.clone()],
            resolver.clone(),
            registry.clone(),
        );
        let source_b = Arc::new(source_for_test_with_capacity(
            vec![primary],
            resolver.clone(),
            registry,
        ));

        assert_eq!(source_a.fetch("one@example").await.unwrap().data, b"A");
        let source_b_for_fetch = source_b.clone();
        let second_fetch =
            tokio::spawn(async move { source_b_for_fetch.fetch("two@example").await });
        wait_for_resolver_calls(&resolver, "primary", 2).await;
        tokio::task::yield_now().await;
        assert_eq!(resolver.calls_for("primary"), 2);
        assert!(
            timeout(Duration::from_millis(100), &mut second_accepted_rx)
                .await
                .is_err(),
            "a second task opened a stream before the first task released its retained lease"
        );

        drop(source_a);
        assert_eq!(
            timeout(Duration::from_secs(3), second_fetch)
                .await
                .expect("second task remained blocked after capacity was released")
                .unwrap()
                .unwrap()
                .data,
            b"A"
        );
        second_accepted_rx.await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn saturated_primary_uses_an_available_backup_before_waiting() {
        let primary_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let primary_port = primary_listener.local_addr().unwrap().port();
        let backup_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let backup_port = backup_listener.local_addr().unwrap().port();
        let primary_server = tokio::spawn(async move {
            let (stream, _) = primary_listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            greet_and_authenticate(&mut reader, "alice", "secret").await;
            assert!(matches!(
                read_command(&mut reader).await.as_str(),
                "ARTICLE <first@example>" | "ARTICLE <second@example>"
            ));
            write_test_article(&mut reader).await;
        });
        let backup_server = tokio::spawn(async move {
            let (stream, _) = backup_listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            greet_and_authenticate(&mut reader, "alice", "secret").await;
            assert!(matches!(
                read_command(&mut reader).await.as_str(),
                "ARTICLE <first@example>" | "ARTICLE <second@example>"
            ));
            write_test_article(&mut reader).await;
        });
        let registry = Arc::new(ProviderConnectionCapacityRegistry::default());
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::from([
                ("primary".into(), credentials("alice", "secret")),
                ("backup".into(), credentials("alice", "secret")),
            ]),
            calls: Mutex::new(Vec::new()),
        });
        let mut primary = profile("primary", primary_port, 0);
        primary.max_connections = 1;
        let mut backup = profile("backup", backup_port, 0);
        backup.max_connections = 1;
        let source_a = Arc::new(source_for_test_with_capacity(
            vec![primary.clone(), backup.clone()],
            resolver.clone(),
            registry.clone(),
        ));
        let source_b = Arc::new(source_for_test_with_capacity(
            vec![primary, backup],
            resolver,
            registry,
        ));

        let (first, second) = timeout(Duration::from_secs(3), async {
            tokio::join!(
                source_a.fetch("first@example"),
                source_b.fetch("second@example")
            )
        })
        .await
        .expect("a full primary provider blocked a task despite a free backup");

        assert_eq!(first.unwrap().data, b"A");
        assert_eq!(second.unwrap().data, b"A");
        primary_server.await.unwrap();
        backup_server.await.unwrap();
    }

    #[tokio::test]
    async fn cooled_down_backup_is_asked_before_an_article_is_declared_missing() {
        let primary_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let primary_port = primary_listener.local_addr().unwrap().port();
        let backup_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let backup_port = backup_listener.local_addr().unwrap().port();
        let primary_server = tokio::spawn(async move {
            let (stream, _) = primary_listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            greet_and_authenticate(&mut reader, "alice", "secret").await;
            assert_eq!(read_command(&mut reader).await, "ARTICLE <missing@example>");
            reader
                .get_mut()
                .write_all(b"430 article unavailable\r\n")
                .await
                .unwrap();
        });
        let backup_server = tokio::spawn(async move {
            let (stream, _) = backup_listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            greet_and_authenticate(&mut reader, "bob", "secret").await;
            assert_eq!(read_command(&mut reader).await, "ARTICLE <missing@example>");
            write_test_article(&mut reader).await;
        });
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::from([
                ("primary".into(), credentials("alice", "secret")),
                ("backup".into(), credentials("bob", "secret")),
            ]),
            calls: Mutex::new(Vec::new()),
        });
        let source = source_for_test(
            vec![
                profile("primary", primary_port, 0),
                profile("backup", backup_port, 1),
            ],
            resolver,
        );
        source.pool.mark_failure(
            "backup",
            &NntpError::Io(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "reset",
            )),
        );
        assert_eq!(source.pool.ordered_profiles().len(), 1);

        let part = timeout(Duration::from_secs(3), source.fetch("missing@example"))
            .await
            .expect("cooled-down backup fetch timed out")
            .expect("article was declared missing without asking the cooled-down backup");

        assert_eq!(part.data, b"A");
        primary_server.await.unwrap();
        backup_server.await.unwrap();
    }

    #[tokio::test]
    async fn permanent_error_from_a_cooled_down_backup_is_returned() {
        let primary_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let primary_port = primary_listener.local_addr().unwrap().port();
        let backup_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let backup_port = backup_listener.local_addr().unwrap().port();
        let primary_server = tokio::spawn(async move {
            let (stream, _) = primary_listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            greet_and_authenticate(&mut reader, "alice", "secret").await;
            assert_eq!(read_command(&mut reader).await, "ARTICLE <missing@example>");
            reader
                .get_mut()
                .write_all(b"430 article unavailable\r\n")
                .await
                .unwrap();
        });
        let backup_server = tokio::spawn(async move {
            let (stream, _) = backup_listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            greet_and_authenticate(&mut reader, "bob", "secret").await;
            assert_eq!(read_command(&mut reader).await, "ARTICLE <missing@example>");
            reader
                .get_mut()
                .write_all(b"500 command not understood\r\n")
                .await
                .unwrap();
        });
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::from([
                ("primary".into(), credentials("alice", "secret")),
                ("backup".into(), credentials("bob", "secret")),
            ]),
            calls: Mutex::new(Vec::new()),
        });
        let source = source_for_test(
            vec![
                profile("primary", primary_port, 0),
                profile("backup", backup_port, 1),
            ],
            resolver,
        );
        source.pool.mark_failure(
            "backup",
            &NntpError::Io(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "reset",
            )),
        );

        let result = timeout(Duration::from_secs(3), source.fetch("missing@example"))
            .await
            .expect("permanent backup error fetch timed out");

        assert!(
            matches!(&result, Err(ArticleFetchError::Failed(message)) if message.contains("500")),
            "{result:?}"
        );
        primary_server.await.unwrap();
        backup_server.await.unwrap();
    }

    fn single_connection_source(port: u16) -> NntpArticleSource {
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::from([("primary".into(), credentials("alice", "secret"))]),
            calls: Mutex::new(Vec::new()),
        });
        source_for_test(vec![profile("primary", port, 0)], resolver)
    }

    #[tokio::test]
    async fn pipelining_multiplies_the_fetch_window() {
        let source = single_connection_source(1);
        assert_eq!(source.concurrency(), PIPELINE_DEPTH);
    }

    #[tokio::test]
    async fn commands_are_written_ahead_of_the_first_response() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            greet_and_authenticate(&mut reader, "alice", "secret").await;
            let mut commands = Vec::new();
            for _ in 0..PIPELINE_DEPTH {
                commands.push(read_command(&mut reader).await);
            }
            for _ in 0..PIPELINE_DEPTH {
                write_test_article(&mut reader).await;
            }
            commands
        });
        let source = single_connection_source(port);

        let results = timeout(Duration::from_secs(5), async {
            tokio::join!(
                source.fetch("a@example"),
                source.fetch("b@example"),
                source.fetch("c@example")
            )
        })
        .await
        .expect("pipelined fetches stalled");

        assert_eq!(results.0.unwrap().data, b"A");
        assert_eq!(results.1.unwrap().data, b"A");
        assert_eq!(results.2.unwrap().data, b"A");
        let mut commands = server.await.unwrap();
        commands.sort();
        assert_eq!(
            commands,
            [
                "ARTICLE <a@example>",
                "ARTICLE <b@example>",
                "ARTICLE <c@example>"
            ]
        );
    }

    #[tokio::test]
    async fn missing_article_mid_window_fails_only_that_id() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_by_server = accepted.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                accepted_by_server.fetch_add(1, Ordering::SeqCst);
                let mut reader = BufReader::new(stream);
                greet_and_authenticate(&mut reader, "alice", "secret").await;
                let mut ids = Vec::new();
                for _ in 0..PIPELINE_DEPTH {
                    ids.push(read_command(&mut reader).await);
                }
                for id in &ids {
                    if id == "ARTICLE <gone@example>" {
                        reader
                            .get_mut()
                            .write_all(b"430 no such article\r\n")
                            .await
                            .unwrap();
                    } else {
                        write_test_article(&mut reader).await;
                    }
                }
                assert_eq!(read_command(&mut reader).await, "ARTICLE <later@example>");
                write_test_article(&mut reader).await;
            }
        });
        let source = single_connection_source(port);

        let (first, second, third) = timeout(Duration::from_secs(5), async {
            tokio::join!(
                source.fetch("one@example"),
                source.fetch("gone@example"),
                source.fetch("two@example")
            )
        })
        .await
        .expect("pipelined fetches stalled");

        assert_eq!(first.unwrap().data, b"A");
        assert!(matches!(second, Err(ArticleFetchError::Unavailable(_))));
        assert_eq!(third.unwrap().data, b"A");
        assert_eq!(source.fetch("later@example").await.unwrap().data, b"A");
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    async fn connection_drop_mid_window_requeues_unanswered_ids() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            greet_and_authenticate(&mut reader, "alice", "secret").await;
            let mut first_ids = Vec::new();
            for _ in 0..PIPELINE_DEPTH {
                first_ids.push(read_command(&mut reader).await);
            }
            write_test_article(&mut reader).await;
            drop(reader);

            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            greet_and_authenticate(&mut reader, "alice", "secret").await;
            let mut second_ids = Vec::new();
            for _ in 0..PIPELINE_DEPTH - 1 {
                second_ids.push(read_command(&mut reader).await);
            }
            for _ in &second_ids {
                write_test_article(&mut reader).await;
            }
            (first_ids, second_ids)
        });
        let source = single_connection_source(port);

        let results = timeout(Duration::from_secs(5), async {
            tokio::join!(
                source.fetch("a@example"),
                source.fetch("b@example"),
                source.fetch("c@example")
            )
        })
        .await
        .expect("requeued fetches stalled");

        assert_eq!(results.0.unwrap().data, b"A");
        assert_eq!(results.1.unwrap().data, b"A");
        assert_eq!(results.2.unwrap().data, b"A");
        let (first_ids, mut second_ids) = server.await.unwrap();
        assert_eq!(first_ids.len(), PIPELINE_DEPTH);
        second_ids.sort();
        let mut expected = first_ids[1..].to_vec();
        expected.sort();
        assert_eq!(second_ids, expected);
        assert_eq!(source.pool.ordered_profiles_with_preference(None).len(), 1);
    }

    #[tokio::test]
    async fn fresh_connection_loss_fails_only_the_oldest_request() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            greet_and_authenticate(&mut reader, "alice", "secret").await;
            let mut first_ids = Vec::new();
            for _ in 0..PIPELINE_DEPTH {
                first_ids.push(read_command(&mut reader).await);
            }
            drop(reader);

            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            greet_and_authenticate(&mut reader, "alice", "secret").await;
            for _ in 0..PIPELINE_DEPTH - 1 {
                read_command(&mut reader).await;
            }
            for _ in 0..PIPELINE_DEPTH - 1 {
                write_test_article(&mut reader).await;
            }
            first_ids
        });
        let source = single_connection_source(port);

        let results = timeout(Duration::from_secs(5), async {
            tokio::join!(
                source.fetch("a@example"),
                source.fetch("b@example"),
                source.fetch("c@example")
            )
        })
        .await
        .expect("requeued fetches stalled");

        let outcomes = [results.0, results.1, results.2];
        let failed = outcomes.iter().filter(|result| result.is_err()).count();
        assert_eq!(failed, 1, "only the oldest request carries the error");
        assert!(outcomes
            .iter()
            .filter_map(|result| result.as_ref().ok())
            .all(|part| part.data == b"A"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_fetches_use_separate_pooled_connections() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let mut readers = Vec::new();
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(stream);
                greet_and_authenticate(&mut reader, "alice", "secret").await;
                readers.push(reader);
            }
            for reader in &mut readers {
                assert!(read_command(reader).await.starts_with("ARTICLE <"));
            }
            for reader in &mut readers {
                write_test_article(reader).await;
            }
        });
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::from([("primary".into(), credentials("alice", "secret"))]),
            calls: Mutex::new(Vec::new()),
        });
        let mut primary = profile("primary", port, 0);
        primary.max_connections = 2;
        let mut source = source_for_test(vec![primary], resolver);
        source.pipeline_depth = 1;
        assert_eq!(source.concurrency(), 2);

        let (first, second) = timeout(Duration::from_secs(3), async {
            tokio::join!(source.fetch("a@example"), source.fetch("b@example"))
        })
        .await
        .expect("concurrent fetches were serialized on one connection");

        assert_eq!(first.unwrap().data, b"A");
        assert_eq!(second.unwrap().data, b"A");
        server.await.unwrap();
    }

    fn source_with_connections(port: u16, max_connections: u32) -> NntpArticleSource {
        let mut primary = profile("primary", port, 0);
        primary.max_connections = max_connections;
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::new(),
            calls: Mutex::new(Vec::new()),
        });
        source_for_test(vec![primary], resolver)
    }

    async fn accept_greeted(listener: &TcpListener, greeting: &[u8]) -> BufReader<TcpStream> {
        let (stream, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        reader.get_mut().write_all(greeting).await.unwrap();
        reader
    }

    async fn serve_articles(mut reader: BufReader<TcpStream>) {
        let mut line = String::new();
        while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
            line.clear();
            write_test_article(&mut reader).await;
        }
    }

    async fn leased_connection(
        source: &NntpArticleSource,
        profile: &UsenetProviderProfile,
    ) -> LeasedNntpConnection {
        LeasedNntpConnection {
            _capacity_lease: source
                .connection_capacity
                .try_acquire(profile)
                .unwrap()
                .unwrap(),
            connection: NntpConnection::connect(profile, None).await.unwrap(),
        }
    }

    #[tokio::test]
    async fn a_reused_stream_takes_a_queued_retry_once_it_has_answered() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            serve_articles(accept_greeted(&listener, b"200 ready\r\n").await).await;
        });
        let source = source_with_connections(port, 1);
        let session = Arc::new(ProfileSession::default());
        let leased = leased_connection(&source, &profile("primary", port, 0)).await;
        let receivers = [
            ("a@x", false),
            ("b@x", false),
            ("c@x", false),
            ("retry@x", true),
        ]
        .map(|(id, fresh_only)| session.enqueue(id, fresh_only, PIPELINE_DEPTH, 1).2);
        session.pipeline().drivers = 1;
        spawn_driver(
            session.clone(),
            leased,
            true,
            CancellationToken::new(),
            PIPELINE_DEPTH,
        );

        timeout(Duration::from_secs(3), async {
            for receiver in receivers {
                assert!(matches!(receiver.await, Ok(ArticleReply::Article(_))));
            }
        })
        .await
        .expect("the retried article was left in the queue");
    }

    #[test]
    fn the_last_stream_to_leave_hands_a_queued_retry_back() {
        let session = ProfileSession::default();
        let mut receiver = session.enqueue("retry@x", true, PIPELINE_DEPTH, 1).2;
        session.pipeline().drivers = 2;
        session.release_driver(0);

        assert!(session
            .take_batch(PIPELINE_DEPTH, true, 0, &mut None)
            .is_none());

        assert!(matches!(receiver.try_recv(), Ok(ArticleReply::Requeue)));
    }

    #[tokio::test]
    async fn an_idle_stream_gives_up_its_capacity_while_a_retry_waits() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            serve_articles(accept_greeted(&listener, b"200 ready\r\n").await).await;
        });
        let source = source_with_connections(port, 1);
        let primary = profile("primary", port, 0);
        let session = ProfileSession::default();
        let mut leased = Some(leased_connection(&source, &primary).await);
        let _receiver = session.enqueue("retry@x", true, PIPELINE_DEPTH, 1).2;
        session.pipeline().drivers = 2;

        assert!(session
            .take_batch(PIPELINE_DEPTH, true, 0, &mut leased)
            .is_none());

        assert!(session.take_idle().is_none());
        assert!(source
            .connection_capacity
            .try_acquire(&primary)
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn a_retry_that_needs_a_new_login_takes_over_the_slot_of_an_idle_stream() {
        for admission in [ConnectionAdmission::Wait, ConnectionAdmission::Immediate] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                let mut held = Vec::new();
                loop {
                    held.push(accept_greeted(&listener, b"200 ready\r\n").await);
                }
            });
            let source = source_with_connections(port, 1);
            let primary = profile("primary", port, 0);
            let session = ProfileSession::default();
            session.put_idle(leased_connection(&source, &primary).await);

            let checkout = source.checkout_connection(&session, &primary, admission, true);
            let fresh = timeout(Duration::from_secs(3), checkout)
                .await
                .expect("the retry waited for a slot that its own task holds")
                .unwrap();

            assert!(matches!(fresh, Some((_, false))));
            assert!(session.take_idle().is_none());
            assert!(source
                .connection_capacity
                .try_acquire(&primary)
                .unwrap()
                .is_none());
        }
    }

    #[tokio::test]
    async fn articles_spread_over_free_connections_before_pipelining() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let mut readers = Vec::new();
            for _ in 0..3 {
                readers.push(accept_greeted(&listener, b"200 ready\r\n").await);
            }
            for reader in &mut readers {
                assert!(read_command(reader).await.starts_with("ARTICLE <"));
            }
            for reader in &mut readers {
                write_test_article(reader).await;
            }
        });
        let source = source_with_connections(port, 3);

        let (a, b, c) = timeout(Duration::from_secs(3), async {
            tokio::join!(
                source.fetch("a@x"),
                source.fetch("b@x"),
                source.fetch("c@x")
            )
        })
        .await
        .expect("articles were packed onto one connection");

        assert!(a.is_ok() && b.is_ok() && c.is_ok());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_refused_spare_connection_leaves_its_article_to_the_others() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_by_server = accepted.clone();
        tokio::spawn(async move {
            let first = accept_greeted(&listener, b"200 ready\r\n").await;
            accepted_by_server.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(serve_articles(first));
            loop {
                accept_greeted(&listener, b"502 too many connections\r\n").await;
                accepted_by_server.fetch_add(1, Ordering::SeqCst);
            }
        });
        let source = source_with_connections(port, 3);

        timeout(Duration::from_secs(3), async {
            let (a, b, c) = tokio::join!(
                source.fetch("a@x"),
                source.fetch("b@x"),
                source.fetch("c@x")
            );
            assert!(a.is_ok() && b.is_ok() && c.is_ok(), "{a:?} {b:?} {c:?}");
            let session = source.profile_sessions.session_for("primary");
            while session.pipeline().drivers > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let (d, e) = tokio::join!(source.fetch("d@x"), source.fetch("e@x"));
            assert!(d.is_ok() && e.is_ok());
        })
        .await
        .expect("fetches stalled");

        assert_eq!(accepted.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_provider_that_refuses_every_connection_fails_over_in_one_round() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let backup_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let backup_port = backup_listener.local_addr().unwrap().port();
        let refused = Arc::new(AtomicUsize::new(0));
        let refused_by_server = refused.clone();
        tokio::spawn(async move {
            loop {
                accept_greeted(&listener, b"502 too many connections\r\n").await;
                refused_by_server.fetch_add(1, Ordering::SeqCst);
            }
        });
        tokio::spawn(async move {
            loop {
                let reader = accept_greeted(&backup_listener, b"200 ready\r\n").await;
                tokio::spawn(serve_articles(reader));
            }
        });
        let mut primary = profile("primary", port, 0);
        primary.max_connections = 3;
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::new(),
            calls: Mutex::new(Vec::new()),
        });
        let source = source_for_test(vec![primary, profile("backup", backup_port, 1)], resolver);

        let (a, b, c) = timeout(Duration::from_secs(3), async {
            tokio::join!(
                source.fetch("a@x"),
                source.fetch("b@x"),
                source.fetch("c@x")
            )
        })
        .await
        .expect("failover stalled");

        assert!(a.is_ok() && b.is_ok() && c.is_ok(), "{a:?} {b:?} {c:?}");
        assert_eq!(refused.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_hung_spare_connection_does_not_hold_back_an_answered_article() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let first = accept_greeted(&listener, b"200 ready\r\n").await;
            tokio::spawn(serve_articles(first));
            let _hung = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let source = source_with_connections(port, 2);
        let capacity = source.connection_capacity.clone();
        let primary = source.pool.profiles()[0].clone();

        let (a, b) = timeout(Duration::from_secs(3), async {
            tokio::join!(source.fetch("a@x"), source.fetch("b@x"))
        })
        .await
        .expect("an answered article waited for the spare connection");

        assert!(a.is_ok() && b.is_ok());
        drop(source);
        timeout(Duration::from_secs(3), async {
            let first = capacity.acquire(&primary).await.unwrap();
            let second = capacity.acquire(&primary).await.unwrap();
            drop((first, second));
        })
        .await
        .expect("the hung dial outlived its source");
    }

    #[tokio::test]
    async fn a_slow_spare_connection_is_kept_for_later() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let first = accept_greeted(&listener, b"200 ready\r\n").await;
            tokio::spawn(serve_articles(first));
            let (second, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            let mut second = BufReader::new(second);
            second.get_mut().write_all(b"200 ready\r\n").await.unwrap();
            serve_articles(second).await;
        });
        let source = source_with_connections(port, 2);
        let session = source.profile_sessions.session_for("primary");

        timeout(Duration::from_secs(3), async {
            let (a, b) = tokio::join!(source.fetch("a@x"), source.fetch("b@x"));
            assert!(a.is_ok() && b.is_ok());
            while session.idle.lock().unwrap().len() < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the spare connection was thrown away");
    }

    #[tokio::test]
    async fn a_stale_spare_refusal_does_not_fail_a_requeued_article() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (first, _) = listener.accept().await.unwrap();
            accept_greeted(&listener, b"502 too many connections\r\n").await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            let mut first = BufReader::new(first);
            first.get_mut().write_all(b"200 ready\r\n").await.unwrap();
            read_command(&mut first).await;
            read_command(&mut first).await;
            drop(first);
            serve_articles(accept_greeted(&listener, b"200 ready\r\n").await).await;
        });
        let source = source_with_connections(port, 2);

        let (a, b) = timeout(Duration::from_secs(3), async {
            tokio::join!(source.fetch("a@x"), source.fetch("b@x"))
        })
        .await
        .expect("fetches stalled");

        assert!(a.is_err());
        assert!(b.is_ok(), "{b:?}");
    }

    #[tokio::test]
    async fn a_dropped_fresh_connection_is_retried_after_a_backoff() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut dropped = accept_greeted(&listener, b"200 ready\r\n").await;
            read_command(&mut dropped).await;
            drop(dropped);
            serve_articles(accept_greeted(&listener, b"200 ready\r\n").await).await;
        });
        let mut source = source_with_connections(port, 1);
        source.retry_backoff = &[Duration::ZERO];
        source.received.store(1, Ordering::Relaxed);

        let part = timeout(Duration::from_secs(3), source.fetch("a@x"))
            .await
            .expect("the retry stalled");

        assert_eq!(part.unwrap().data, b"A");
    }

    async fn limited_plan(allowed: usize) -> (u16, Arc<AtomicUsize>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let refused = Arc::new(AtomicUsize::new(0));
        let refused_by_server = refused.clone();
        tokio::spawn(async move {
            for _ in 0..allowed {
                let reader = accept_greeted(&listener, b"200 ready\r\n").await;
                tokio::spawn(serve_articles(reader));
            }
            loop {
                accept_greeted(&listener, b"502 too many connections\r\n").await;
                refused_by_server.fetch_add(1, Ordering::SeqCst);
            }
        });
        (port, refused)
    }

    #[tokio::test]
    async fn a_plan_limit_below_the_setting_does_not_fail_a_large_file() {
        for allowed in [1, 2] {
            let (port, refused) = limited_plan(allowed).await;
            let source = source_with_connections(port, 5);
            let names: Vec<String> = (0..60).map(|i| format!("{i}@x")).collect();

            let parts = timeout(
                Duration::from_secs(5),
                futures_util::future::join_all(names.iter().map(|name| source.fetch(name))),
            )
            .await
            .expect("fetches stalled");

            let failed = parts.iter().filter(|part| part.is_err()).count();
            assert_eq!(failed, 0, "with {allowed} allowed");
            let refused = refused.load(Ordering::SeqCst);
            assert!(refused <= 10, "{refused} refused logins");
        }
    }

    #[tokio::test]
    async fn a_server_that_drops_everyone_and_refuses_is_asked_once_per_wait() {
        const WAITS: [Duration; 3] = [Duration::from_millis(50); 3];
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let refused = Arc::new(AtomicUsize::new(0));
        let refused_by_server = refused.clone();
        tokio::spawn(async move {
            let mut streams = Vec::new();
            for _ in 0..4 {
                streams.push(accept_greeted(&listener, b"200 ready\r\n").await);
            }
            for stream in &mut streams {
                read_command(stream).await;
                write_test_article(stream).await;
            }
            drop(streams);
            loop {
                accept_greeted(&listener, b"502 too many connections\r\n").await;
                refused_by_server.fetch_add(1, Ordering::SeqCst);
            }
        });
        let mut source = source_with_connections(port, 4);
        source.retry_backoff = &WAITS;
        let names: Vec<String> = (0..40).map(|i| format!("{i}@x")).collect();

        let parts = timeout(
            Duration::from_secs(5),
            futures_util::future::join_all(names.iter().map(|name| source.fetch(name))),
        )
        .await
        .expect("fetches stalled");

        assert_eq!(parts.iter().filter(|part| part.is_ok()).count(), 4);
        let refused = refused.load(Ordering::SeqCst);
        assert!((1..=16).contains(&refused), "{refused} refused logins");
    }

    #[test]
    fn one_login_at_a_time_finds_out_whether_a_full_plan_has_room() {
        let session = ProfileSession::default();
        assert!(session.pipeline().may_dial() && session.pipeline().may_dial());

        session.pipeline().spare_after = Some(Instant::now());
        assert!(session.pipeline().may_dial());
        let hold = session.pipeline().spare_after;
        assert!(!session.pipeline().may_dial());
        session.login_accepted(hold);
        assert!(session.pipeline().may_dial() && session.pipeline().may_dial());

        session.pipeline().drivers = 2;
        session.release_refused(&NntpError::Timeout);
        session.login_accepted(None);
        assert!(!session.pipeline().may_dial());
    }

    #[test]
    fn after_a_refusal_articles_wait_only_for_a_live_connection() {
        let session = ProfileSession::default();
        let mut state = session.pipeline();
        state.drivers = 1;
        state.inflight = 1;
        state.spare_after = Some(Instant::now() + SPARE_DIAL_HOLDOFF);
        drop(state);
        let (_, alone, _) = session.enqueue("a@x", false, 1, 8);
        session.pipeline().connected = 1;
        let (_, beside, _) = session.enqueue("b@x", false, 1, 8);
        assert!(alone == NewDriver::Required && beside == NewDriver::None);
    }

    #[tokio::test]
    async fn a_provider_that_never_delivered_fails_without_a_backoff() {
        const LONG: [Duration; 1] = [Duration::from_secs(60)];
        let (port, _) = limited_plan(0).await;
        let mut source = source_with_connections(port, 1);
        source.retry_backoff = &LONG;

        let result = timeout(Duration::from_secs(3), source.fetch("a@x"))
            .await
            .expect("the error came late");

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn cancelling_ends_a_retry_backoff() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (refused_tx, refused_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            accept_greeted(&listener, b"502 too many connections\r\n").await;
            let _ = refused_tx.send(());
        });
        const LONG: [Duration; 1] = [Duration::from_secs(60)];
        let mut source = source_with_connections(port, 1);
        source.retry_backoff = &LONG;
        source.received.store(1, Ordering::Relaxed);
        let cancel = source.cancel.clone();

        let (result, ()) = timeout(Duration::from_secs(3), async {
            tokio::join!(source.fetch("a@x"), async {
                refused_rx.await.unwrap();
                tokio::time::sleep(Duration::from_millis(100)).await;
                cancel.cancel();
            })
        })
        .await
        .expect("cancel did not end the backoff");

        assert!(matches!(
            result,
            Err(ArticleFetchError::Failed(message)) if message.contains("Download cancelled")
        ));
    }

    #[tokio::test]
    async fn cancelling_while_waiting_for_capacity_releases_the_waiter() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (first, _) = listener.accept().await.unwrap();
            let mut first_reader = BufReader::new(first);
            greet_and_authenticate(&mut first_reader, "alice", "secret").await;
            assert_eq!(
                read_command(&mut first_reader).await,
                "ARTICLE <one@example>"
            );
            write_test_article(&mut first_reader).await;

            let (third, _) = listener.accept().await.unwrap();
            let mut third_reader = BufReader::new(third);
            greet_and_authenticate(&mut third_reader, "alice", "secret").await;
            assert_eq!(
                read_command(&mut third_reader).await,
                "ARTICLE <three@example>"
            );
            write_test_article(&mut third_reader).await;
        });
        let registry = Arc::new(ProviderConnectionCapacityRegistry::default());
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::from([("primary".into(), credentials("alice", "secret"))]),
            calls: Mutex::new(Vec::new()),
        });
        let primary = profile("primary", port, 0);
        let source_a = source_for_test_with_capacity(
            vec![primary.clone()],
            resolver.clone(),
            registry.clone(),
        );
        let source_b = Arc::new(source_for_test_with_capacity(
            vec![primary.clone()],
            resolver.clone(),
            registry.clone(),
        ));
        let wait_cancel = source_b.cancel.clone();

        assert_eq!(source_a.fetch("one@example").await.unwrap().data, b"A");
        let source_b_for_fetch = source_b.clone();
        let blocked_fetch =
            tokio::spawn(async move { source_b_for_fetch.fetch("two@example").await });
        wait_for_resolver_calls(&resolver, "primary", 2).await;
        tokio::task::yield_now().await;
        assert_eq!(resolver.calls_for("primary"), 2);
        wait_cancel.cancel();
        let error = timeout(Duration::from_secs(3), blocked_fetch)
            .await
            .expect("cancelled task remained queued for provider capacity")
            .unwrap()
            .unwrap_err();
        assert!(
            matches!(error, ArticleFetchError::Failed(message) if message.contains("Download cancelled"))
        );

        drop(source_b);
        drop(source_a);
        let source_c = source_for_test_with_capacity(vec![primary], resolver, registry);
        assert_eq!(
            timeout(Duration::from_secs(3), source_c.fetch("three@example"))
                .await
                .expect("cancelled waiter kept the provider capacity blocked")
                .unwrap()
                .data,
            b"A"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn failed_connect_releases_the_capacity_lease() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (failed, _) = listener.accept().await.unwrap();
            let mut failed_reader = BufReader::new(failed);
            failed_reader
                .get_mut()
                .write_all(b"400 temporarily unavailable\r\n")
                .await
                .unwrap();

            let (healthy, _) = listener.accept().await.unwrap();
            let mut healthy_reader = BufReader::new(healthy);
            greet_and_authenticate(&mut healthy_reader, "alice", "secret").await;
            assert_eq!(
                read_command(&mut healthy_reader).await,
                "ARTICLE <two@example>"
            );
            write_test_article(&mut healthy_reader).await;
        });
        let registry = Arc::new(ProviderConnectionCapacityRegistry::default());
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::from([("primary".into(), credentials("alice", "secret"))]),
            calls: Mutex::new(Vec::new()),
        });
        let primary = profile("primary", port, 0);
        let failed_source = source_for_test_with_capacity(
            vec![primary.clone()],
            resolver.clone(),
            registry.clone(),
        );
        let healthy_source = source_for_test_with_capacity(vec![primary], resolver, registry);

        assert!(matches!(
            failed_source.fetch("one@example").await,
            Err(ArticleFetchError::Failed(_))
        ));
        assert_eq!(
            timeout(Duration::from_secs(3), healthy_source.fetch("two@example"))
                .await
                .expect("failed connection kept provider capacity leased")
                .unwrap()
                .data,
            b"A"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn failover_keeps_cached_credentials_scoped_to_each_profile() {
        let first = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let first_port = first.local_addr().unwrap().port();
        let second = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let second_port = second.local_addr().unwrap().port();
        let first_server = tokio::spawn(async move {
            let (stream, _) = first.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            greet_and_authenticate(&mut reader, "alice", "first-secret").await;
            assert_eq!(read_command(&mut reader).await, "ARTICLE <one@example>");
            reader
                .get_mut()
                .write_all(b"430 article unavailable\r\n")
                .await
                .unwrap();
        });
        let second_server = tokio::spawn(async move {
            let (stream, _) = second.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            greet_and_authenticate(&mut reader, "bob", "second-secret").await;
            assert_eq!(read_command(&mut reader).await, "ARTICLE <one@example>");
            write_test_article(&mut reader).await;
        });
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::from([
                ("first".into(), credentials("alice", "first-secret")),
                ("second".into(), credentials("bob", "second-secret")),
            ]),
            calls: Mutex::new(Vec::new()),
        });
        let source = source_for_test(
            vec![
                profile("first", first_port, 0),
                profile("second", second_port, 1),
            ],
            resolver.clone(),
        );

        timeout(Duration::from_secs(3), async {
            assert_eq!(source.fetch("one@example").await.unwrap().data, b"A");
            first_server.await.unwrap();
            second_server.await.unwrap();
        })
        .await
        .expect("fake NNTP failover test timed out");

        assert_eq!(resolver.calls_for("first"), 1);
        assert_eq!(resolver.calls_for("second"), 1);
    }

    #[test]
    fn corrupt_articles_become_repairable_holes_after_provider_failover() {
        let error = article_fetch_error(NntpError::ArticleCorrupt {
            message: "pcrc32 mismatch".into(),
        });

        assert!(
            matches!(error, ArticleFetchError::Unavailable(message) if message.contains("invalid yEnc"))
        );
    }

    #[test]
    fn insufficient_par2_recovery_keeps_a_structured_task_summary() {
        let unavailable = vec!["archive.part1.rar:[3, 6]".to_string()];
        let error = UsenetDownloadError::from_par2_error(
            Par2Error::InsufficientRecovery {
                needed: 184,
                available: 62,
            },
            &unavailable,
        );

        assert_eq!(
            error.repair_failure(),
            Some(&UsenetRepairFailure {
                needed_blocks: 184,
                available_blocks: 62,
                partials_retained: true,
            })
        );
        assert_eq!(
            error.to_string(),
            "PAR2 recovery is insufficient: need 184 blocks, have 62; unavailable segments: archive.part1.rar:[3, 6]"
        );
    }

    #[test]
    fn task_article_bytes_uses_the_manifest_segment_byte_unit() {
        let metadata = UsenetTaskData {
            files: vec![UsenetTaskFile {
                name: "sample.bin".into(),
                subject: "sample.bin yEnc".into(),
                groups: vec!["alt.binaries.example".into()],
                segments: vec![
                    UsenetTaskSegment {
                        number: 1,
                        bytes: 17,
                        message_id: "one".into(),
                    },
                    UsenetTaskSegment {
                        number: 2,
                        bytes: 19,
                        message_id: "two".into(),
                    },
                ],
            }],
            ..Default::default()
        };

        assert_eq!(task_article_bytes(&metadata).unwrap(), 36);
    }

    #[tokio::test]
    async fn resumes_a_finalized_output_before_applying_collision_naming() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("sample.bin");
        let segments = vec![NzbSegment {
            number: 1,
            bytes: 2,
            message_id: "one".into(),
        }];
        let mut sidecar = ResumeSidecar::new(manifest_sha256(&segments));
        sidecar.expected_size = Some(2);
        sidecar.completed_bytes = 2;
        sidecar.completed_segments.insert(1);
        sidecar.segment_receipts.insert(
            1,
            ResumeSegment {
                offset: 0,
                length: 2,
                sha256: hex::encode(Sha256::digest(b"OK")),
            },
        );
        sidecar
            .save_atomic(&resume_sidecar_path(&output))
            .await
            .unwrap();
        tokio::fs::write(&output, b"OK").await.unwrap();

        let reservation = reserve_output_path(dir.path(), "sample.bin", &segments)
            .await
            .unwrap();

        assert_eq!(reservation.output, output);
    }

    #[tokio::test]
    async fn malformed_resume_sidecar_is_replaced_by_a_fresh_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("sample.bin");
        let segments = vec![NzbSegment {
            number: 1,
            bytes: 2,
            message_id: "one".into(),
        }];
        tokio::fs::write(resume_sidecar_path(&output), b"{truncated")
            .await
            .unwrap();

        let reservation = reserve_output_path(dir.path(), "sample.bin", &segments)
            .await
            .unwrap();

        assert_eq!(reservation.output, output);
    }

    #[tokio::test]
    async fn resume_sidecar_directory_occupies_output_slot() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("sample.bin");
        tokio::fs::create_dir(resume_sidecar_path(&output))
            .await
            .unwrap();

        assert!(!output_slot_is_available(&output).await.unwrap());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn broken_resume_sidecar_symlink_occupies_output_slot() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("sample.bin");
        let sidecar = resume_sidecar_path(&output);
        std::os::unix::fs::symlink(dir.path().join("missing-sidecar"), &sidecar).unwrap();

        assert!(!output_slot_is_available(&output).await.unwrap());
    }

    #[tokio::test]
    async fn reserves_a_distinct_output_for_concurrent_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let segments = vec![NzbSegment {
            number: 1,
            bytes: 2,
            message_id: "one".into(),
        }];

        let first = reserve_output_path(dir.path(), "sample.bin", &segments)
            .await
            .unwrap();
        let second = reserve_output_path(dir.path(), "sample.bin", &segments)
            .await
            .unwrap();

        assert_eq!(first.output, dir.path().join("sample.bin"));
        assert_eq!(second.output, dir.path().join("sample (1).bin"));
    }

    #[tokio::test]
    async fn reserves_casefolded_names_as_one_output_slot() {
        let dir = tempfile::tempdir().unwrap();
        let segments = vec![NzbSegment {
            number: 1,
            bytes: 2,
            message_id: "one".into(),
        }];

        let first = reserve_output_path(dir.path(), "Sample.bin", &segments)
            .await
            .unwrap();
        let second = reserve_output_path(dir.path(), "sample.bin", &segments)
            .await
            .unwrap();

        assert_eq!(first.output, dir.path().join("Sample.bin"));
        assert_eq!(second.output, dir.path().join("sample (1).bin"));
    }

    #[test]
    fn active_time_limit_is_checked_during_assembly() {
        let tracker = ActiveTimeTracker {
            started_at: Instant::now() - Duration::from_secs(2),
            credential_wait: Arc::new(Mutex::new(Duration::ZERO)),
        };

        assert!(ensure_usenet_active_time(&tracker, 1).is_err());
    }

    #[test]
    fn capacity_wait_reports_the_archive_limit_when_no_active_time_remains() {
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::new(),
            calls: Mutex::new(Vec::new()),
        });
        let mut source = source_for_test(vec![profile("primary", 1, 0)], resolver);
        source.max_active_seconds = 1;
        source.active_time = ActiveTimeTracker {
            started_at: Instant::now() - Duration::from_secs(2),
            credential_wait: Arc::new(Mutex::new(Duration::ZERO)),
        };

        assert!(matches!(
            source.remaining_active_time(),
            Err(NntpError::Protocol { message, .. }) if message.contains("archive limit")
        ));
    }

    #[test]
    fn credential_wait_does_not_consume_active_time() {
        let tracker = ActiveTimeTracker::new();
        tracker.record_credential_wait(Duration::from_secs(60));

        assert_eq!(tracker.active_elapsed(), Duration::ZERO);
    }

    #[test]
    fn task_cleanup_override_wins_over_global_default() {
        let metadata = UsenetTaskData {
            options: crate::engine::task::UsenetTaskOptions {
                cleanup_mode: Some("delete-par2".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut options = Map::new();
        options.insert(
            "usenet-cleanup-mode".into(),
            Value::String("delete-par2-and-archives".into()),
        );

        assert_eq!(
            cleanup_mode_for_task(&metadata, &options),
            CleanupMode::DeletePar2
        );
        let keep = UsenetTaskData {
            options: crate::engine::task::UsenetTaskOptions {
                cleanup_mode: Some("keep-all".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(cleanup_mode_for_task(&keep, &options), CleanupMode::KeepAll);
        assert_eq!(
            cleanup_mode_for_task(&UsenetTaskData::default(), &Map::new()),
            CleanupMode::KeepAll
        );
    }

    #[test]
    fn cleanup_failure_after_verified_success_is_reported_as_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let stuck = dir.path().join("release.par2");
        fs::create_dir(&stuck).unwrap();
        let removable = dir.path().join("release.vol00+01.par2");
        fs::write(&removable, b"x").unwrap();

        assert_eq!(
            run_cleanup(CleanupMode::DeletePar2, &[stuck, removable.clone()]),
            Some("cleanup-incomplete")
        );
        assert_eq!(
            run_cleanup(CleanupMode::DeletePar2, std::slice::from_ref(&removable)),
            None
        );
        assert!(!removable.exists());
        assert_eq!(run_cleanup(CleanupMode::KeepAll, &[]), None);
    }

    #[test]
    fn cleanup_inputs_list_parity_files_and_never_archive_volumes() {
        let dir = tempfile::tempdir().unwrap();
        let par2_output = dir.path().join("release.vol00+01.par2");
        let rar_output = dir.path().join("release.part01.rar");
        let par2_part = partial_path(&par2_output);
        let rar_part = partial_path(&rar_output);
        let par2_sidecar = resume_sidecar_path(&par2_output);
        let rar_sidecar = resume_sidecar_path(&rar_output);
        let lock = fs::File::create(dir.path().join("lock")).unwrap();
        let assembled = vec![
            AssembledTaskFile {
                index: 0,
                name: "release.vol00+01.par2".into(),
                is_parity: true,
                report: AssemblyReport {
                    output: par2_output.clone(),
                    part_path: par2_part.clone(),
                    sidecar_path: par2_sidecar.clone(),
                    manifest_sha256: String::new(),
                    expected_size: None,
                    completed_bytes: 0,
                    unavailable_segments: Vec::new(),
                    complete: true,
                },
                _reservation: OutputReservation {
                    output: par2_output,
                    _lock_path: dir.path().join("lock"),
                    lock_file: Some(lock),
                    was_finished: false,
                },
            },
            AssembledTaskFile {
                index: 1,
                name: "release.part01.rar".into(),
                is_parity: false,
                report: AssemblyReport {
                    output: rar_output.clone(),
                    part_path: rar_part.clone(),
                    sidecar_path: rar_sidecar.clone(),
                    manifest_sha256: String::new(),
                    expected_size: None,
                    completed_bytes: 0,
                    unavailable_segments: Vec::new(),
                    complete: true,
                },
                _reservation: OutputReservation {
                    output: rar_output,
                    _lock_path: dir.path().join("lock-2"),
                    lock_file: Some(fs::File::create(dir.path().join("lock-2")).unwrap()),
                    was_finished: false,
                },
            },
        ];

        let par2 = cleanup_inputs(&assembled, &[]);
        assert!(par2.contains(&par2_part));
        assert!(!par2.contains(&par2_sidecar));
        assert!(!par2.contains(&rar_part) && !par2.contains(&rar_sidecar));
        assert_eq!(par2.len(), 2);
    }

    #[test]
    fn cleanup_inputs_ignore_a_lone_archive_volume() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("release.part01.rar");
        let lock = fs::File::create(dir.path().join("lock")).unwrap();
        let assembled = vec![AssembledTaskFile {
            index: 0,
            name: "release.part01.rar".into(),
            is_parity: false,
            report: AssemblyReport {
                output: output.clone(),
                part_path: partial_path(&output),
                sidecar_path: resume_sidecar_path(&output),
                manifest_sha256: String::new(),
                expected_size: None,
                completed_bytes: 0,
                unavailable_segments: Vec::new(),
                complete: true,
            },
            _reservation: OutputReservation {
                output,
                _lock_path: dir.path().join("lock"),
                lock_file: Some(lock),
                was_finished: false,
            },
        }];

        assert!(cleanup_inputs(&assembled, &[]).is_empty());
    }

    #[test]
    fn cleanup_inputs_preserves_incomplete_parity_receipts() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("release.vol00+01.par2");
        let lock = fs::File::create(dir.path().join("lock")).unwrap();
        let assembled = vec![AssembledTaskFile {
            index: 0,
            name: "release.vol00+01.par2".into(),
            is_parity: true,
            report: AssemblyReport {
                output: output.clone(),
                part_path: partial_path(&output),
                sidecar_path: resume_sidecar_path(&output),
                manifest_sha256: String::new(),
                expected_size: None,
                completed_bytes: 0,
                unavailable_segments: vec![2],
                complete: false,
            },
            _reservation: OutputReservation {
                output,
                _lock_path: dir.path().join("lock"),
                lock_file: Some(lock),
                was_finished: false,
            },
        }];

        assert!(cleanup_inputs(&assembled, &[]).is_empty());
    }

    #[test]
    fn cleanup_inputs_accept_a_durably_promoted_repaired_parity_file() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("release.vol00+01.par2");
        let lock = fs::File::create(dir.path().join("lock")).unwrap();
        let assembled = vec![AssembledTaskFile {
            index: 0,
            name: "release.vol00+01.par2".into(),
            is_parity: true,
            report: AssemblyReport {
                output: output.clone(),
                part_path: partial_path(&output),
                sidecar_path: resume_sidecar_path(&output),
                manifest_sha256: String::new(),
                expected_size: Some(10),
                completed_bytes: 4,
                unavailable_segments: vec![2],
                complete: false,
            },
            _reservation: OutputReservation {
                output: output.clone(),
                _lock_path: dir.path().join("lock"),
                lock_file: Some(lock),
                was_finished: false,
            },
        }];

        assert_eq!(cleanup_inputs(&assembled, &[output]).len(), 2);
    }

    #[test]
    fn output_reservation_keeps_lock_file_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("reservation.lock");
        let reservation = OutputReservation {
            output: dir.path().join("output"),
            _lock_path: lock_path.clone(),
            lock_file: Some(fs::File::create(&lock_path).unwrap()),
            was_finished: false,
        };
        assert!(lock_path.exists());
        drop(reservation);
        assert!(lock_path.exists());
    }

    #[test]
    fn recovery_volume_picks_cover_the_need_with_the_fewest_blocks() {
        use crate::engine::usenet::file_role;
        let names = [
            "a.vol000+01.par2",
            "a.vol001+02.par2",
            "a.vol003+04.par2",
            "a.vol007+08.par2",
        ];
        let roles: Vec<FileRole> = names.iter().map(|name| file_role(name)).collect();
        let all = [0, 1, 2, 3];
        assert_eq!(pick_recovery_volumes(&all, &roles, 1), [0]);
        assert_eq!(pick_recovery_volumes(&all, &roles, 3), [2]);
        assert_eq!(pick_recovery_volumes(&all, &roles, 8), [3]);
        assert_eq!(pick_recovery_volumes(&all, &roles, 10), [3, 1]);
        assert_eq!(pick_recovery_volumes(&all, &roles, 100).len(), 4);
        assert!(pick_recovery_volumes(&[], &roles, 1).is_empty());
    }

    #[test]
    fn volumes_without_a_block_count_are_taken_only_after_counted_ones() {
        use crate::engine::usenet::file_role;
        let names = ["a.vol1.par2", "a.vol000+02.par2"];
        let roles: Vec<FileRole> = names.iter().map(|name| file_role(name)).collect();
        assert_eq!(pick_recovery_volumes(&[0, 1], &roles, 2), [1]);
        assert_eq!(pick_recovery_volumes(&[0, 1], &roles, 3), [1, 0]);
    }

    #[tokio::test]
    async fn volume_local_state_counts_as_requested() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("a.vol0+1.par2");
        assert!(!volume_has_local_state(dir.path(), "a.vol0+1.par2").await);
        fs::write(partial_path(&output), b"x").unwrap();
        assert!(volume_has_local_state(dir.path(), "a.vol0+1.par2").await);
    }

    fn yenc_article(name: &str, data: &[u8], part: Option<(u64, u64, u64)>) -> Vec<u8> {
        let mut out = Vec::new();
        match part {
            Some((begin, end, total)) => {
                out.extend_from_slice(
                    format!("=ybegin part=1 total=2 line=128 size={total} name={name}\r\n")
                        .as_bytes(),
                );
                out.extend_from_slice(format!("=ypart begin={begin} end={end}\r\n").as_bytes());
            }
            None => out.extend_from_slice(
                format!("=ybegin line=128 size={} name={name}\r\n", data.len()).as_bytes(),
            ),
        }
        let mut line = Vec::new();
        for byte in data {
            let encoded = byte.wrapping_add(42);
            let mut piece = Vec::new();
            if matches!(encoded, 0 | 10 | 13 | 61) {
                piece.push(b'=');
                piece.push(encoded.wrapping_add(64));
            } else {
                piece.push(encoded);
            }
            if line.len() + piece.len() > 128 {
                flush_yenc_line(&mut out, &mut line);
            }
            line.extend(piece);
        }
        flush_yenc_line(&mut out, &mut line);
        match part {
            Some(_) => {
                out.extend_from_slice(format!("=yend size={} part=1\r\n", data.len()).as_bytes())
            }
            None => out.extend_from_slice(format!("=yend size={}\r\n", data.len()).as_bytes()),
        }
        out
    }

    fn flush_yenc_line(out: &mut Vec<u8>, line: &mut Vec<u8>) {
        if line.is_empty() {
            return;
        }
        if line[0] == b'.' {
            out.push(b'.');
        }
        out.extend_from_slice(line);
        out.extend_from_slice(b"\r\n");
        line.clear();
    }

    async fn spawn_article_server(
        articles: HashMap<String, Vec<u8>>,
    ) -> (u16, Arc<Mutex<Vec<String>>>) {
        spawn_watched_article_server(articles, |_| {}).await
    }

    async fn spawn_watched_article_server(
        articles: HashMap<String, Vec<u8>>,
        on_request: impl Fn(&str) + Send + Sync + 'static,
    ) -> (u16, Arc<Mutex<Vec<String>>>) {
        let on_request = Arc::new(on_request);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requested = Arc::new(Mutex::new(Vec::new()));
        let seen = requested.clone();
        let articles = Arc::new(articles);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let articles = articles.clone();
                let seen = seen.clone();
                let on_request = on_request.clone();
                tokio::spawn(async move {
                    let mut reader = BufReader::new(stream);
                    reader
                        .get_mut()
                        .write_all(b"200 fake NNTP server ready\r\n")
                        .await
                        .ok();
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                            break;
                        }
                        let command = line.trim_end();
                        if let Some(id) = command
                            .strip_prefix("ARTICLE <")
                            .and_then(|rest| rest.strip_suffix('>'))
                        {
                            on_request(id);
                            seen.lock().unwrap().push(id.to_string());
                            match articles.get(id) {
                                Some(body) => {
                                    let stream = reader.get_mut();
                                    stream.write_all(b"220 article follows\r\n").await.ok();
                                    stream.write_all(body).await.ok();
                                    stream.write_all(b".\r\n").await.ok();
                                }
                                None => {
                                    reader
                                        .get_mut()
                                        .write_all(b"430 no such article\r\n")
                                        .await
                                        .ok();
                                }
                            }
                        } else if command.starts_with("QUIT") {
                            reader.get_mut().write_all(b"205 bye\r\n").await.ok();
                            break;
                        } else {
                            reader
                                .get_mut()
                                .write_all(b"500 unknown command\r\n")
                                .await
                                .ok();
                        }
                    }
                });
            }
        });
        (port, requested)
    }

    struct Par2Scenario {
        task: DownloadTask,
        options: Map<String, Value>,
        articles: HashMap<String, Vec<u8>>,
        index_bytes: u64,
        volume_bytes: u64,
        // A file of another program that appears when an article is asked for
        intruder: Option<(&'static str, PathBuf)>,
        told: Vec<(PathBuf, bool)>,
    }

    fn par2_scenario(dir: &Path, lose_second_half: bool, port_hint: u16) -> Par2Scenario {
        let parity = tempfile::tempdir().unwrap();
        let data = b"ABCDEFGH";
        let parity_files =
            crate::engine::usenet_par2::tests::write_fixture(parity.path(), "data.bin", data, true);
        let index = fs::read(&parity_files[0]).unwrap();
        let volume = fs::read(&parity_files[1]).unwrap();
        let mut articles = HashMap::new();
        articles.insert(
            "data-1@t".to_string(),
            yenc_article("data.bin", &data[..4], Some((1, 4, 8))),
        );
        if !lose_second_half {
            articles.insert(
                "data-2@t".to_string(),
                yenc_article("data.bin", &data[4..], Some((5, 8, 8))),
            );
        }
        articles.insert(
            "index-1@t".to_string(),
            yenc_article("sample.par2", &index, None),
        );
        articles.insert(
            "volume-1@t".to_string(),
            yenc_article("sample.vol00+1.par2", &volume, None),
        );
        let file = |name: &str, segments: &[(u32, u64, &str)]| UsenetTaskFile {
            name: name.into(),
            subject: name.into(),
            groups: Vec::new(),
            segments: segments
                .iter()
                .map(|(number, bytes, id)| UsenetTaskSegment {
                    number: *number,
                    bytes: *bytes,
                    message_id: (*id).into(),
                })
                .collect(),
        };
        let metadata = UsenetTaskData {
            files: vec![
                file("data.bin", &[(1, 4, "data-1@t"), (2, 4, "data-2@t")]),
                file("sample.par2", &[(1, index.len() as u64, "index-1@t")]),
                file(
                    "sample.vol00+1.par2",
                    &[(1, volume.len() as u64, "volume-1@t")],
                ),
            ],
            ..Default::default()
        };
        let task = DownloadTask {
            dir: dir.to_string_lossy().into_owned(),
            usenet: Some(metadata),
            ..Default::default()
        };
        let mut options = Map::new();
        options.insert(
            "usenet-profiles".into(),
            serde_json::to_value(vec![profile("primary", port_hint, 0)]).unwrap(),
        );
        Par2Scenario {
            task,
            options,
            articles,
            index_bytes: index.len() as u64,
            volume_bytes: volume.len() as u64,
            intruder: None,
            told: Vec::new(),
        }
    }

    fn colliding_names_scenario(dir: &Path, lose_second_half: bool) -> Par2Scenario {
        let parity = tempfile::tempdir().unwrap();
        let data = b"ABCDEFGH";
        let parity_files =
            crate::engine::usenet_par2::tests::write_fixture(parity.path(), "A.bin", data, false);
        let index = fs::read(&parity_files[0]).unwrap();
        let mut articles = HashMap::new();
        articles.insert(
            "upper-1@t".to_string(),
            yenc_article("A.bin", &data[..4], Some((1, 4, 8))),
        );
        if !lose_second_half {
            articles.insert(
                "upper-2@t".to_string(),
                yenc_article("A.bin", &data[4..], Some((5, 8, 8))),
            );
        }
        articles.insert("lower-1@t".to_string(), yenc_article("a.bin", data, None));
        articles.insert(
            "index-1@t".to_string(),
            yenc_article("sample.par2", &index, None),
        );
        let file = |name: &str, segments: &[(u32, u64, &str)]| UsenetTaskFile {
            name: name.into(),
            subject: name.into(),
            groups: Vec::new(),
            segments: segments
                .iter()
                .map(|(number, bytes, id)| UsenetTaskSegment {
                    number: *number,
                    bytes: *bytes,
                    message_id: (*id).into(),
                })
                .collect(),
        };
        let metadata = UsenetTaskData {
            files: vec![
                file("A.bin", &[(1, 4, "upper-1@t"), (2, 4, "upper-2@t")]),
                file("a.bin", &[(1, 8, "lower-1@t")]),
                file("sample.par2", &[(1, index.len() as u64, "index-1@t")]),
            ],
            ..Default::default()
        };
        Par2Scenario {
            task: DownloadTask {
                dir: dir.to_string_lossy().into_owned(),
                usenet: Some(metadata),
                ..Default::default()
            },
            options: Map::new(),
            articles,
            index_bytes: index.len() as u64,
            volume_bytes: 0,
            intruder: None,
            told: Vec::new(),
        }
    }

    async fn run_scenario(
        lose_second_half: bool,
    ) -> (
        Result<UsenetDownloadOutput, UsenetDownloadError>,
        Vec<String>,
        u64,
        tempfile::TempDir,
        Par2Scenario,
    ) {
        run_scenario_with_cleanup(lose_second_half, None).await
    }

    async fn run_scenario_with_cleanup(
        lose_second_half: bool,
        cleanup_mode: Option<&str>,
    ) -> (
        Result<UsenetDownloadOutput, UsenetDownloadError>,
        Vec<String>,
        u64,
        tempfile::TempDir,
        Par2Scenario,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut scenario = par2_scenario(dir.path(), lose_second_half, 0);
        if let Some(mode) = cleanup_mode {
            scenario
                .options
                .insert("usenet-cleanup-mode".into(), Value::String(mode.into()));
        }
        run_built_scenario(dir, scenario).await
    }

    async fn run_built_scenario(
        dir: tempfile::TempDir,
        mut scenario: Par2Scenario,
    ) -> (
        Result<UsenetDownloadOutput, UsenetDownloadError>,
        Vec<String>,
        u64,
        tempfile::TempDir,
        Par2Scenario,
    ) {
        let intruder = scenario.intruder.clone();
        let on_request = move |id: &str| {
            if let Some((_, path)) = intruder.as_ref().filter(|(article, _)| *article == id) {
                fs::write(path, b"a file of the user").unwrap();
            }
        };
        let (port, requested) =
            spawn_watched_article_server(scenario.articles.clone(), on_request).await;
        scenario.options.insert(
            "usenet-profiles".into(),
            serde_json::to_value(vec![profile("primary", port, 0)]).unwrap(),
        );
        let completed = Arc::new(AtomicU64::new(0));
        let total = Arc::new(AtomicU64::new(0));
        let (event_tx, events) = tokio::sync::mpsc::unbounded_channel();
        let result = timeout(
            Duration::from_secs(20),
            run_usenet_download_with_resolver_and_capacity(
                &scenario.task,
                &scenario.options,
                completed,
                total.clone(),
                Arc::new(AtomicU64::new(0)),
                CancellationToken::new(),
                Arc::new(EmptyUsenetCredentialResolver),
                Arc::new(ProviderConnectionCapacityRegistry::default()),
                Throttle::unlimited(),
                Some(event_tx),
            ),
        )
        .await
        .expect("usenet run timed out");
        scenario.told = told_outputs(events);
        let requested = requested.lock().unwrap().clone();
        (
            result,
            requested,
            total.load(Ordering::Relaxed),
            dir,
            scenario,
        )
    }

    fn told_outputs(
        mut events: tokio::sync::mpsc::UnboundedReceiver<UsenetEvent>,
    ) -> Vec<(PathBuf, bool)> {
        std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|event| match event {
                UsenetEvent::Output {
                    path, is_finished, ..
                } => Some((path, is_finished)),
                UsenetEvent::Stage(_) => None,
            })
            .collect()
    }

    struct TransferCounts {
        completed: u64,
        received: u64,
        requested: Vec<String>,
        outputs: Vec<(PathBuf, bool)>,
    }

    async fn run_for_transfer_counts(
        dir: &Path,
        articles: HashMap<String, Vec<u8>>,
    ) -> (
        Result<UsenetDownloadOutput, UsenetDownloadError>,
        TransferCounts,
    ) {
        let (port, requested) = spawn_article_server(articles).await;
        let task = DownloadTask {
            dir: dir.to_string_lossy().into_owned(),
            usenet: Some(UsenetTaskData {
                files: vec![UsenetTaskFile {
                    name: "data.bin".into(),
                    subject: "data.bin".into(),
                    groups: Vec::new(),
                    segments: vec![
                        UsenetTaskSegment {
                            number: 1,
                            bytes: 4,
                            message_id: "half-1@t".into(),
                        },
                        UsenetTaskSegment {
                            number: 2,
                            bytes: 4,
                            message_id: "half-2@t".into(),
                        },
                    ],
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut options = Map::new();
        options.insert(
            "usenet-profiles".into(),
            serde_json::to_value(vec![profile("primary", port, 0)]).unwrap(),
        );
        let completed = Arc::new(AtomicU64::new(0));
        let received = Arc::new(AtomicU64::new(0));
        let (event_tx, events) = tokio::sync::mpsc::unbounded_channel();
        let result = timeout(
            Duration::from_secs(20),
            run_usenet_download_with_resolver_and_capacity(
                &task,
                &options,
                completed.clone(),
                Arc::new(AtomicU64::new(0)),
                received.clone(),
                CancellationToken::new(),
                Arc::new(EmptyUsenetCredentialResolver),
                Arc::new(ProviderConnectionCapacityRegistry::default()),
                Throttle::unlimited(),
                Some(event_tx),
            ),
        )
        .await
        .expect("usenet run timed out");
        let requested = requested.lock().unwrap().clone();
        (
            result,
            TransferCounts {
                completed: completed.load(Ordering::Relaxed),
                received: received.load(Ordering::Relaxed),
                requested,
                outputs: told_outputs(events),
            },
        )
    }

    #[tokio::test]
    async fn a_download_tells_which_file_it_writes_and_when_it_is_finished() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("data.bin"), b"a file of the user").unwrap();
        let ours = dir.path().join("data (1).bin");
        let half =
            |name: &str, data, part| (name.to_string(), yenc_article("data.bin", data, part));
        let first = half("half-1@t", b"ABCD", Some((1, 4, 8)));
        let second = half("half-2@t", b"EFGH", Some((5, 8, 8)));

        let (result, counts) = run_for_transfer_counts(dir.path(), HashMap::from([first])).await;
        assert!(result.is_err(), "the second half is missing");
        assert_eq!(counts.outputs, [(ours.clone(), false)]);

        let (result, counts) = run_for_transfer_counts(dir.path(), HashMap::from([second])).await;
        result.unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            counts.outputs,
            [(ours.clone(), false), (ours.clone(), true)]
        );

        let (_, counts) = run_for_transfer_counts(dir.path(), HashMap::new()).await;
        assert_eq!(counts.outputs, [(ours, true)]);
    }

    #[tokio::test]
    async fn received_counts_fetched_article_bytes_and_not_restored_progress() {
        let dir = tempfile::tempdir().unwrap();
        let data = b"ABCDEFGH";
        let first = yenc_article("data.bin", &data[..4], Some((1, 4, 8)));
        let second = yenc_article("data.bin", &data[4..], Some((5, 8, 8)));
        let wire_bytes = |article: &[u8]| (article.len() + b".\r\n".len()) as u64;

        let (result, counts) = run_for_transfer_counts(
            dir.path(),
            HashMap::from([("half-1@t".to_string(), first.clone())]),
        )
        .await;
        assert!(result.is_err(), "the second half is missing");
        assert_eq!(counts.received, wire_bytes(&first));

        let (result, counts) = run_for_transfer_counts(
            dir.path(),
            HashMap::from([
                ("half-1@t".to_string(), first),
                ("half-2@t".to_string(), second.clone()),
            ]),
        )
        .await;
        result.unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(counts.requested, ["half-2@t"]);
        assert_eq!(counts.completed, 8);
        assert_eq!(counts.received, wire_bytes(&second));
        assert_eq!(fs::read(dir.path().join("data.bin")).unwrap(), data);
    }

    #[tokio::test]
    async fn a_changed_file_keeps_its_name_when_its_articles_are_gone() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("data.bin");
        let articles = HashMap::from([
            (
                "half-1@t".to_string(),
                yenc_article("data.bin", b"ABCD", Some((1, 4, 8))),
            ),
            (
                "half-2@t".to_string(),
                yenc_article("data.bin", b"EFGH", Some((5, 8, 8))),
            ),
        ]);
        let path = dir.path();
        let run = |articles| async move { run_for_transfer_counts(path, articles).await.0 };
        assert!(run(articles.clone()).await.is_ok());

        for changed in [&b"ABCDxxxx"[..], b"ABCDEFGH and a note"] {
            fs::write(&file, changed).unwrap();
            assert!(run(HashMap::new()).await.is_err());
            assert_eq!(fs::read(&file).unwrap(), changed);
            assert!(!partial_path(&file).exists());
        }
        fs::write(&file, b"ABCDxxxx").unwrap();
        assert!(run(articles).await.is_ok());
        assert_eq!(fs::read(&file).unwrap(), b"ABCDEFGH");
    }

    #[tokio::test]
    async fn undamaged_downloads_never_request_recovery_volumes() {
        let (result, requested, total, dir, scenario) = run_scenario(false).await;
        let UsenetDownloadOutput {
            outputs, warning, ..
        } = result.unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(warning, None);

        assert!(
            !requested.iter().any(|id| id == "volume-1@t"),
            "{requested:?}"
        );
        assert_eq!(total, 8 + scenario.index_bytes);
        assert_eq!(fs::read(dir.path().join("data.bin")).unwrap(), b"ABCDEFGH");
        assert!(!dir.path().join("sample.vol00+1.par2").exists());
        assert_eq!(outputs.len(), 2);
    }

    #[tokio::test]
    async fn damage_fetches_the_recovery_volume_and_counts_it_once_requested() {
        let (result, requested, total, dir, scenario) = run_scenario(true).await;
        result.unwrap_or_else(|error| panic!("{error}"));

        assert!(
            requested.iter().any(|id| id == "volume-1@t"),
            "{requested:?}"
        );
        assert_eq!(total, 8 + scenario.index_bytes + scenario.volume_bytes);
        let repaired = dir.path().join("data.bin");
        assert_eq!(scenario.told[0], (repaired.clone(), false));
        assert_eq!(scenario.told.last(), Some(&(repaired, true)));
        assert_eq!(fs::read(dir.path().join("data.bin")).unwrap(), b"ABCDEFGH");
    }

    #[tokio::test]
    async fn a_repaired_file_is_told_even_when_the_next_set_fails() {
        let dir = tempfile::tempdir().unwrap();
        let mut scenario = par2_scenario(dir.path(), true, 0);
        let parity = tempfile::tempdir().unwrap();
        let data = b"ABCDEFGH";
        let set = crate::engine::usenet_par2::tests::write_set_fixture(
            parity.path(),
            [2; 16],
            [3; 16],
            "next.bin",
            "next",
            data,
            true,
        );
        let [index, volume] = [&set[0], &set[1]].map(|path| fs::read(path).unwrap());
        let segment = |number, bytes: usize, id: &str| UsenetTaskSegment {
            number,
            bytes: bytes as u64,
            message_id: id.into(),
        };
        for (name, id, bytes, part) in [
            ("next.bin", "next-1@t", &data[..4], Some((1, 4, 8))),
            ("next.par2", "next-index@t", &index, None),
            ("next.vol00+1.par2", "next-volume@t", &volume, None),
        ] {
            let mut segments = vec![segment(1, bytes.len(), id)];
            segments.extend(part.map(|_| segment(2, 4, "next-lost@t")));
            let files = &mut scenario.task.usenet.as_mut().unwrap().files;
            files.push(UsenetTaskFile {
                name: name.into(),
                subject: name.into(),
                groups: Vec::new(),
                segments,
            });
            let article = yenc_article(name, bytes, part);
            scenario.articles.insert(id.into(), article);
        }
        let [repaired, taken] = ["data.bin", "next.bin"].map(|name| dir.path().join(name));
        scenario.intruder = Some(("next-volume@t", taken.clone()));

        let (result, _, _, _dir, scenario) = run_built_scenario(dir, scenario).await;

        let error = result.err().unwrap().to_string();
        assert!(error.contains("appeared while"), "{error}");
        assert_eq!(fs::read(&repaired).unwrap(), data);
        assert!(scenario.told.contains(&(repaired, true)));
        assert!(!scenario.told.contains(&(taken.clone(), true)));
        assert_eq!(fs::read(&taken).unwrap(), b"a file of the user");
    }

    #[tokio::test]
    async fn the_retired_archive_cleanup_choice_finishes_without_a_warning() {
        let (result, _, _, dir, _) =
            run_scenario_with_cleanup(false, Some("delete-par2-and-volumes")).await;
        let output = result.unwrap_or_else(|error| panic!("{error}"));

        assert_eq!(output.warning, None);
        assert_eq!(fs::read(dir.path().join("data.bin")).unwrap(), b"ABCDEFGH");
    }

    #[tokio::test]
    async fn a_complete_download_with_colliding_names_finishes_with_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let mut scenario = colliding_names_scenario(dir.path(), false);
        scenario.options.insert(
            "usenet-cleanup-mode".into(),
            Value::String("delete-par2".into()),
        );

        let (result, _, _, dir, _) = run_built_scenario(dir, scenario).await;
        let output = result.unwrap_or_else(|error| panic!("{error}"));

        assert_eq!(output.warning, Some("par2-unverified"));
        assert_eq!(output.outputs.len(), 3);
        assert!(dir.path().join("sample.par2").exists());
    }

    #[tokio::test]
    async fn an_incomplete_download_with_colliding_names_still_fails() {
        let dir = tempfile::tempdir().unwrap();
        let scenario = colliding_names_scenario(dir.path(), true);

        let (result, _, _, _dir, _) = run_built_scenario(dir, scenario).await;
        let Err(error) = result else {
            panic!("a download that needs repair must fail when PAR2 cannot run");
        };

        assert!(
            error
                .to_string()
                .contains("collides on case-insensitive filesystems"),
            "{error}"
        );
    }

    async fn spawn_timed_article_server(
        articles: HashMap<String, Vec<u8>>,
        delay: Duration,
    ) -> (u16, Arc<Mutex<Vec<(Instant, Instant)>>>, Arc<AtomicUsize>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = Arc::new(Mutex::new(Vec::new()));
        let accepted = Arc::new(AtomicUsize::new(0));
        let log = served.clone();
        let connections = accepted.clone();
        let articles = Arc::new(articles);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                connections.fetch_add(1, Ordering::Relaxed);
                let articles = articles.clone();
                let log = log.clone();
                tokio::spawn(async move {
                    let mut reader = BufReader::new(stream);
                    if reader
                        .get_mut()
                        .write_all(b"200 fake NNTP server ready\r\n")
                        .await
                        .is_err()
                    {
                        return;
                    }
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                            break;
                        }
                        let command = line.trim_end();
                        let Some(id) = command
                            .strip_prefix("ARTICLE <")
                            .and_then(|rest| rest.strip_suffix('>'))
                        else {
                            if command.starts_with("QUIT") {
                                let _ = reader.get_mut().write_all(b"205 bye\r\n").await;
                                break;
                            }
                            let _ = reader.get_mut().write_all(b"500 unknown command\r\n").await;
                            continue;
                        };
                        let started = Instant::now();
                        tokio::time::sleep(delay).await;
                        let response = match articles.get(id) {
                            Some(body) => {
                                let mut response = b"220 article follows\r\n".to_vec();
                                response.extend_from_slice(body);
                                response.extend_from_slice(b".\r\n");
                                response
                            }
                            None => b"430 no such article\r\n".to_vec(),
                        };
                        if reader.get_mut().write_all(&response).await.is_err() {
                            break;
                        }
                        log.lock().unwrap().push((started, Instant::now()));
                    }
                });
            }
        });
        (port, served, accepted)
    }

    fn throughput_post(
        files: usize,
        articles_per_file: usize,
        article_bytes: usize,
    ) -> (UsenetTaskData, HashMap<String, Vec<u8>>) {
        let mut articles = HashMap::new();
        let mut task_files = Vec::new();
        for file_index in 0..files {
            let name = format!("post.{file_index:03}.bin");
            let total = (articles_per_file * article_bytes) as u64;
            let mut segments = Vec::new();
            for part in 0..articles_per_file {
                let data = (0..article_bytes)
                    .map(|offset| ((file_index * 7 + part * 13 + offset) % 251) as u8)
                    .collect::<Vec<_>>();
                let begin = (part * article_bytes) as u64 + 1;
                let end = begin + article_bytes as u64 - 1;
                let message_id = format!("f{file_index}-p{part}@bench");
                articles.insert(
                    message_id.clone(),
                    yenc_article(&name, &data, Some((begin, end, total))),
                );
                segments.push(UsenetTaskSegment {
                    number: part as u32 + 1,
                    bytes: article_bytes as u64,
                    message_id,
                });
            }
            task_files.push(UsenetTaskFile {
                name: name.clone(),
                subject: name,
                groups: Vec::new(),
                segments,
            });
        }
        (
            UsenetTaskData {
                files: task_files,
                ..Default::default()
            },
            articles,
        )
    }

    struct BusyStats {
        span: Duration,
        idle: Duration,
        idle_gaps: usize,
        longest_gap: Duration,
        below_full: Duration,
        mean_busy: f64,
    }

    fn busy_stats(intervals: &[(Instant, Instant)], connections: usize) -> BusyStats {
        let mut events = Vec::with_capacity(intervals.len() * 2);
        for (start, end) in intervals {
            events.push((*start, 1i64));
            events.push((*end, -1i64));
        }
        events.sort_by(|left, right| left.0.cmp(&right.0).then(right.1.cmp(&left.1)));
        let first = events.first().map(|event| event.0).unwrap();
        let last = events.last().map(|event| event.0).unwrap();
        let mut busy = 0i64;
        let mut previous = first;
        let mut idle = Duration::ZERO;
        let mut idle_gaps = 0;
        let mut longest_gap = Duration::ZERO;
        let mut below_full = Duration::ZERO;
        let mut busy_seconds = 0f64;
        for (at, delta) in events {
            let step = at - previous;
            if busy == 0 && !step.is_zero() {
                idle += step;
                idle_gaps += 1;
                longest_gap = longest_gap.max(step);
            }
            if (busy as usize) < connections {
                below_full += step;
            }
            busy_seconds += busy as f64 * step.as_secs_f64();
            busy += delta;
            previous = at;
        }
        let span = last - first;
        BusyStats {
            span,
            idle,
            idle_gaps,
            longest_gap,
            below_full,
            mean_busy: busy_seconds / span.as_secs_f64(),
        }
    }

    fn bench_env_list(name: &str, default: &[u64]) -> Vec<u64> {
        std::env::var(name)
            .ok()
            .map(|value| {
                value
                    .split(',')
                    .filter_map(|item| item.trim().parse().ok())
                    .collect::<Vec<_>>()
            })
            .filter(|values| !values.is_empty())
            .unwrap_or_else(|| default.to_vec())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "benchmark"]
    async fn benchmark_idle_time_between_files() {
        const CONNECTIONS: u32 = 30;
        const TOTAL_ARTICLES: usize = 2_800;
        let delays = bench_env_list("RISUKO_USENET_BENCH_DELAYS_MS", &[20, 100]);
        let runs = bench_env_list("RISUKO_USENET_BENCH_RUNS", &[2])[0];
        let article_bytes =
            bench_env_list("RISUKO_USENET_BENCH_ARTICLE_BYTES", &[4096])[0] as usize;
        let layouts = [(40usize, 70usize), (7, 400), (1, TOTAL_ARTICLES)];
        let posts = layouts.map(|(files, per_file)| {
            (
                files,
                per_file,
                throughput_post(files, per_file, article_bytes),
            )
        });
        println!(
            "connections={CONNECTIONS} pipeline_depth={PIPELINE_DEPTH} article_bytes={article_bytes}"
        );
        println!(
            "delay_ms | layout | run | wall_ms | server_span_ms | ideal_ms | no_request_in_flight_ms | gaps | longest_gap_ms | below_{CONNECTIONS}_busy_ms | mean_busy_connections | connections_opened"
        );
        for delay_ms in delays {
            let delay = Duration::from_millis(delay_ms);
            let ideal = delay * TOTAL_ARTICLES.div_ceil(CONNECTIONS as usize) as u32;
            for (files, per_file, (metadata, articles)) in &posts {
                for run in 1..=runs {
                    let (port, served, accepted) =
                        spawn_timed_article_server(articles.clone(), delay).await;
                    let dir = tempfile::tempdir().unwrap();
                    let task = DownloadTask {
                        dir: dir.path().to_string_lossy().into_owned(),
                        usenet: Some(metadata.clone()),
                        ..Default::default()
                    };
                    let mut bench_profile = profile("bench", port, 0);
                    bench_profile.max_connections = CONNECTIONS;
                    let mut options = Map::new();
                    options.insert(
                        "usenet-profiles".into(),
                        serde_json::to_value(vec![bench_profile]).unwrap(),
                    );
                    let started = Instant::now();
                    run_usenet_download_with_resolver_and_capacity(
                        &task,
                        &options,
                        Arc::new(AtomicU64::new(0)),
                        Arc::new(AtomicU64::new(0)),
                        Arc::new(AtomicU64::new(0)),
                        CancellationToken::new(),
                        Arc::new(EmptyUsenetCredentialResolver),
                        Arc::new(ProviderConnectionCapacityRegistry::default()),
                        Throttle::unlimited(),
                        None,
                    )
                    .await
                    .unwrap_or_else(|error| panic!("{error}"));
                    let wall = started.elapsed();
                    let intervals = served.lock().unwrap().clone();
                    assert_eq!(intervals.len(), files * per_file);
                    let stats = busy_stats(&intervals, CONNECTIONS as usize);
                    let ms = |value: Duration| value.as_secs_f64() * 1000.0;
                    println!(
                        "{delay_ms} | {files} x {per_file} | {run} | {:.0} | {:.0} | {:.0} | {:.1} | {} | {:.1} | {:.0} | {:.1} | {}",
                        ms(wall),
                        ms(stats.span),
                        ms(ideal),
                        ms(stats.idle),
                        stats.idle_gaps,
                        ms(stats.longest_gap),
                        ms(stats.below_full),
                        stats.mean_busy,
                        accepted.load(Ordering::Relaxed),
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn partial_multi_set_par2_failure_persists_repaired_set_for_resume() {
        let dir = tempfile::tempdir().unwrap();
        let mut scenario = par2_scenario(dir.path(), true, 0);
        let parity = tempfile::tempdir().unwrap();
        let data = b"ABCDEFGH";
        let set = crate::engine::usenet_par2::tests::write_set_fixture(
            parity.path(),
            [2; 16],
            [3; 16],
            "next.bin",
            "next",
            data,
            true,
        );
        let [index, volume] = [&set[0], &set[1]].map(|path| fs::read(path).unwrap());
        let segment = |number, bytes: usize, id: &str| UsenetTaskSegment {
            number,
            bytes: bytes as u64,
            message_id: id.into(),
        };
        for (name, id, bytes, part) in [
            ("next.bin", "next-1@t", &data[..4], Some((1, 4, 8))),
            ("next.par2", "next-index@t", &index, None),
            ("next.vol00+1.par2", "next-volume@t", &volume, None),
        ] {
            let mut segments = vec![segment(1, bytes.len(), id)];
            segments.extend(part.map(|_| segment(2, 4, "next-lost@t")));
            let files = &mut scenario.task.usenet.as_mut().unwrap().files;
            files.push(UsenetTaskFile {
                name: name.into(),
                subject: name.into(),
                groups: Vec::new(),
                segments,
            });
            scenario
                .articles
                .insert(id.into(), yenc_article(name, bytes, part));
        }
        let [repaired, taken] = ["data.bin", "next.bin"].map(|name| dir.path().join(name));
        scenario.intruder = Some(("next-volume@t", taken.clone()));

        let (result, _, _, dir, mut scenario) = run_built_scenario(dir, scenario).await;
        let error = result.err().unwrap().to_string();
        assert!(error.contains("appeared while"), "{error}");
        assert_eq!(fs::read(&repaired).unwrap(), data);
        assert!(!partial_path(&repaired).exists());
        assert!(scenario.told.contains(&(repaired.clone(), true)));
        assert!(!scenario.told.contains(&(taken.clone(), true)));

        let data_segments = vec![
            NzbSegment {
                number: 1,
                bytes: 4,
                message_id: "data-1@t".into(),
            },
            NzbSegment {
                number: 2,
                bytes: 4,
                message_id: "data-2@t".into(),
            },
        ];
        let sidecar = ResumeSidecar::load(
            &resume_sidecar_path(&repaired),
            &manifest_sha256(&data_segments),
        )
        .await
        .unwrap();
        assert!(sidecar.repaired);
        assert_eq!(sidecar.expected_size, Some(data.len() as u64));

        fs::remove_file(&taken).unwrap();
        scenario.intruder = None;
        scenario.articles.remove("data-1@t");
        scenario.articles.remove("data-2@t");

        let (resumed, requested, _, _dir, _) = run_built_scenario(dir, scenario).await;
        resumed.unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(fs::read(&repaired).unwrap(), data);
        assert_eq!(fs::read(&taken).unwrap(), data);
        assert!(!requested
            .iter()
            .any(|id| id == "data-1@t" || id == "data-2@t"));
    }

    #[tokio::test]
    async fn par2_repair_does_not_emit_finished_when_persisting_repair_metadata_fails() {
        let dir = tempfile::tempdir().unwrap();
        let mut scenario = par2_scenario(dir.path(), true, 0);
        let repaired = dir.path().join("data.bin");
        let sidecar_path = resume_sidecar_path(&repaired);
        let blocked = sidecar_path.clone();
        let (port, _) = spawn_watched_article_server(scenario.articles.clone(), move |id| {
            if id == "volume-1@t" {
                let _ = fs::remove_file(&blocked);
                fs::create_dir_all(&blocked).unwrap();
            }
        })
        .await;
        scenario.options.insert(
            "usenet-profiles".into(),
            serde_json::to_value(vec![profile("primary", port, 0)]).unwrap(),
        );
        let (event_tx, events) = tokio::sync::mpsc::unbounded_channel();
        let result = timeout(
            Duration::from_secs(20),
            run_usenet_download_with_resolver_and_capacity(
                &scenario.task,
                &scenario.options,
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicU64::new(0)),
                CancellationToken::new(),
                Arc::new(EmptyUsenetCredentialResolver),
                Arc::new(ProviderConnectionCapacityRegistry::default()),
                Throttle::unlimited(),
                Some(event_tx),
            ),
        )
        .await
        .expect("usenet run timed out");

        let error = result.err().unwrap().to_string();
        assert!(
            error.contains("persist PAR2 repair resume metadata"),
            "{error}"
        );
        assert!(!repaired.exists());
        assert!(!told_outputs(events).contains(&(repaired, true)));
    }

    #[tokio::test]
    async fn dropping_source_without_cancelling_stops_drivers_and_releases_capacity() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (article_requested_tx, article_requested_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (stalled, _) = listener.accept().await.unwrap();
            let mut stalled_reader = BufReader::new(stalled);
            greet_and_authenticate(&mut stalled_reader, "alice", "secret").await;
            assert_eq!(
                read_command(&mut stalled_reader).await,
                "ARTICLE <first@example>"
            );
            article_requested_tx.send(()).unwrap();

            let (healthy, _) = listener.accept().await.unwrap();
            let mut healthy_reader = BufReader::new(healthy);
            greet_and_authenticate(&mut healthy_reader, "alice", "secret").await;
            assert_eq!(
                read_command(&mut healthy_reader).await,
                "ARTICLE <second@example>"
            );
            write_test_article(&mut healthy_reader).await;
        });
        let registry = Arc::new(ProviderConnectionCapacityRegistry::default());
        let resolver = Arc::new(RecordingResolver {
            credentials: HashMap::from([("primary".into(), credentials("alice", "secret"))]),
            calls: Mutex::new(Vec::new()),
        });
        let stalled_source = source_for_test_with_capacity(
            vec![profile("primary", port, 0)],
            resolver.clone(),
            registry.clone(),
        );
        let outer_cancel = stalled_source.cancel.clone();
        let session = stalled_source.profile_sessions.session_for("primary");
        {
            let fetch = stalled_source.fetch("first@example");
            tokio::pin!(fetch);
            timeout(Duration::from_secs(3), async {
                tokio::select! {
                    _ = &mut fetch => panic!("stalled fetch finished unexpectedly"),
                    result = article_requested_rx => result.unwrap(),
                }
            })
            .await
            .expect("stalled article request was not sent");
        }
        drop(stalled_source);
        assert!(!outer_cancel.is_cancelled());

        let healthy_source =
            source_for_test_with_capacity(vec![profile("primary", port, 0)], resolver, registry);
        assert_eq!(
            timeout(
                Duration::from_secs(3),
                healthy_source.fetch("second@example")
            )
            .await
            .expect("dropped source retained provider capacity")
            .unwrap()
            .data,
            b"A"
        );
        timeout(Duration::from_secs(3), async {
            loop {
                let done = {
                    let state = session.pipeline();
                    state.drivers == 0 && state.connected == 0
                };
                if done {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("detached driver did not exit after source drop");
        server.await.unwrap();
    }

    #[test]
    fn take_batch_drops_abandoned_queued_articles() {
        let session = ProfileSession::default();
        let _ = session.enqueue("abandoned@x", false, PIPELINE_DEPTH, 1);
        let (_, _, _live_rx) = session.enqueue("live@x", false, PIPELINE_DEPTH, 1);
        {
            let mut state = session.pipeline();
            state.drivers = 1;
            state.connected = 1;
        }

        let batch = session
            .take_batch(PIPELINE_DEPTH, false, 0, &mut None)
            .unwrap();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].message_id, "live@x");

        let _ = session.enqueue("abandoned-again@x", false, PIPELINE_DEPTH, 1);
        assert!(session
            .take_batch(PIPELINE_DEPTH, false, 0, &mut None)
            .is_none());
        assert!(session.pipeline().queue.is_empty());
    }

    #[tokio::test]
    async fn enqueue_during_holdoff_with_empty_idle_does_not_inflate_drivers() {
        let session = ProfileSession::default();
        session.pipeline().spare_after = Some(Instant::now() + SPARE_DIAL_HOLDOFF);

        let (_, first, _first_rx) = session.enqueue("a@x", false, PIPELINE_DEPTH, 4);
        let (_, second, _second_rx) = session.enqueue("b@x", false, PIPELINE_DEPTH, 4);

        assert!(first == NewDriver::Required);
        assert!(second == NewDriver::None);
        assert_eq!(session.pipeline().drivers, 1);

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_by_server = accepted.clone();
        tokio::spawn(async move {
            loop {
                let reader = accept_greeted(&listener, b"200 ready\r\n").await;
                accepted_by_server.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(serve_articles(reader));
            }
        });
        let source = source_with_connections(port, 4);
        let live_session = source.profile_sessions.session_for("primary");
        live_session.pipeline().spare_after = Some(Instant::now() + SPARE_DIAL_HOLDOFF);

        let (a, b) = timeout(Duration::from_secs(3), async {
            tokio::join!(source.fetch("a@x"), source.fetch("b@x"))
        })
        .await
        .expect("fetches spun during holdoff");

        assert!(a.is_ok() && b.is_ok());
        assert_eq!(accepted.load(Ordering::SeqCst), 1);

        let idle_session = ProfileSession::default();
        idle_session.put_idle(leased_connection(&source, &source.pool.profiles()[0]).await);
        idle_session.pipeline().spare_after = Some(Instant::now() + SPARE_DIAL_HOLDOFF);
        let (_, first, _rx1) = idle_session.enqueue("c@x", false, PIPELINE_DEPTH, 4);
        let (_, second, _rx2) = idle_session.enqueue("d@x", false, PIPELINE_DEPTH, 4);
        assert!(first == NewDriver::Required);
        assert!(second == NewDriver::Spare);
        assert_eq!(idle_session.pipeline().drivers, 2);
    }

    #[test]
    fn driver_exit_and_break_preserve_connected_le_drivers_invariant() {
        let session = Arc::new(ProfileSession::default());
        session.pipeline().drivers = 1;
        let guard = ConnectedDriverGuard::new(session.clone());
        {
            let state = session.pipeline();
            assert_eq!(state.drivers, 1);
            assert_eq!(state.connected, 1);
        }
        assert!(session
            .take_batch(PIPELINE_DEPTH, false, 0, &mut None)
            .is_none());
        guard.disarm();
        {
            let state = session.pipeline();
            assert_eq!(state.drivers, 0);
            assert_eq!(state.connected, 0);
        }

        let (_, _, mut rx) = session.enqueue("a@x", false, PIPELINE_DEPTH, 1);
        let mut guard = ConnectedDriverGuard::new(session.clone());
        let batch = session
            .take_batch(PIPELINE_DEPTH, false, 0, &mut None)
            .unwrap();
        guard.inflight += batch.len();
        break_connection(
            &mut None,
            VecDeque::from(batch),
            NntpError::Timeout,
            false,
            guard,
        );
        {
            let state = session.pipeline();
            assert_eq!(state.drivers, 0);
            assert_eq!(state.connected, 0);
            assert_eq!(state.inflight, 0);
        }
        assert!(matches!(
            rx.try_recv(),
            Ok(ArticleReply::Failed(NntpError::Timeout))
        ));

        {
            let mut state = session.pipeline();
            state.drivers = 1;
            state.inflight = 1;
        }
        {
            let mut guard = ConnectedDriverGuard::new(session.clone());
            guard.inflight = 1;
            let state = session.pipeline();
            assert_eq!(state.connected, 1);
            assert!(state.connected <= state.drivers);
        }
        let state = session.pipeline();
        assert_eq!(state.drivers, 0);
        assert_eq!(state.connected, 0);
        assert_eq!(state.inflight, 0);
    }

    #[tokio::test]
    async fn release_refused_preserves_idle_connection_and_requeues_stranded() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            serve_articles(accept_greeted(&listener, b"200 ready\r\n").await).await;
        });
        let source = source_with_connections(port, 2);
        let primary = profile("primary", port, 0);
        let session = ProfileSession::default();
        session.put_idle(leased_connection(&source, &primary).await);

        let (_, _, mut rx) = session.enqueue("waiting@x", false, PIPELINE_DEPTH, 2);
        session.release_refused(&NntpError::ServiceUnavailable {
            code: 502,
            message: "too many connections".into(),
        });

        assert!(matches!(rx.try_recv(), Ok(ArticleReply::Requeue)));
        assert!(session.has_idle());
        {
            let state = session.pipeline();
            assert_eq!(state.drivers, 0);
            assert_eq!(state.connected, 0);
            assert!(state.refused.is_none());
            assert!(state.spare_after.is_some());
        }

        session.clear_idle();
        let (_, _, mut rx) = session.enqueue("stranded@x", false, PIPELINE_DEPTH, 2);
        session.release_refused(&NntpError::ServiceUnavailable {
            code: 502,
            message: "too many connections".into(),
        });
        assert!(matches!(
            rx.try_recv(),
            Ok(ArticleReply::Failed(NntpError::ServiceUnavailable {
                code: 502,
                ..
            }))
        ));
    }

    #[tokio::test]
    async fn reopened_finished_file_with_missing_segment_does_not_report_finished() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("data.bin");
        let articles = HashMap::from([
            (
                "half-1@t".to_string(),
                yenc_article("data.bin", b"ABCD", Some((1, 4, 8))),
            ),
            (
                "half-2@t".to_string(),
                yenc_article("data.bin", b"EFGH", Some((5, 8, 8))),
            ),
        ]);
        let (initial, _) = run_for_transfer_counts(dir.path(), articles).await;
        initial.unwrap_or_else(|error| panic!("{error}"));

        fs::write(&file, b"ABCDxxxx").unwrap();
        let (incomplete, counts) = run_for_transfer_counts(dir.path(), HashMap::new()).await;
        assert!(incomplete.is_err());
        assert_eq!(counts.outputs, [(file.clone(), false)]);

        fs::write(&file, b"ABCDEFGH and a note").unwrap();
        let (errored, counts) = run_for_transfer_counts(dir.path(), HashMap::new()).await;
        assert!(errored.is_err());
        assert_eq!(counts.outputs, [(file, false)]);
    }
}
