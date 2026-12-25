// The connections of one task to one provider. Articles wait in one queue and every
// connection pipelines a few of them, so a slow or refused login holds nothing back
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use risuko_util::limiter::Throttle;
use risuko_util::sync::Mutex;
use tokio::sync::{oneshot, Notify};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::capacity::{ProviderConnectionCapacityRegistry, ProviderConnectionLease};
use super::credentials::{UsenetCredentialResolver, UsenetCredentials};
use super::error::NntpError;
use super::nntp::NntpConnection;
use super::profile::UsenetProviderProfile;

pub(super) const PIPELINE_DEPTH: usize = 3;
const LOGIN_HOLD: Duration = Duration::from_secs(10);

pub(super) struct Wire {
    pub(super) capacity: Arc<ProviderConnectionCapacityRegistry>,
    pub(super) resolver: Arc<dyn UsenetCredentialResolver>,
    pub(super) proxy: Option<risuko_http::ProxyConnector>,
    pub(super) throttle: Throttle,
    pub(super) received: Arc<AtomicU64>,
    pub(super) connections: Arc<AtomicU32>,
    pub(super) cancel: CancellationToken,
    pub(super) workers: Mutex<JoinSet<()>>,
}

type Reply = Result<Vec<u8>, NntpError>;

struct Request {
    message_id: String,
    may_wait: bool,
    // Already failed once on a connection that had gone stale
    is_retry: bool,
    reply: oneshot::Sender<Reply>,
}

impl Request {
    fn answer(self, reply: Reply) {
        let _ = self.reply.send(reply);
    }
}

#[derive(Default)]
struct Queue {
    pending: VecDeque<Request>,
    workers: usize,
    dialing: usize,
    parked: usize,
    inflight: usize,
    is_awaiting_capacity: bool,
    // Set by a refused login, only one login at a time may be tried after it
    hold_until: Option<Instant>,
}

impl Queue {
    fn needs_worker(&mut self, limit: usize) -> bool {
        if self.is_awaiting_capacity
            || self.workers >= limit
            || self.pending.len() <= self.parked + self.dialing
        {
            return false;
        }
        match self.hold_until.filter(|_| self.workers > 0) {
            Some(until) if until > Instant::now() => false,
            Some(_) => {
                self.hold_until = Some(Instant::now() + LOGIN_HOLD);
                true
            }
            None => true,
        }
    }

    fn fail_all(&mut self, error: &NntpError) {
        for request in self.pending.drain(..) {
            request.answer(Err(error.clone()));
        }
    }
}

struct Link {
    connection: NntpConnection,
    connections: Arc<AtomicU32>,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.connections.fetch_sub(1, Ordering::Relaxed);
    }
}

enum Exit {
    Leave,
    Redial,
}

pub(super) struct Server {
    profile: UsenetProviderProfile,
    wire: Arc<Wire>,
    queue: Mutex<Queue>,
    work: Notify,
    // Asked once per task, a vault may prompt the user
    credentials: tokio::sync::OnceCell<Option<UsenetCredentials>>,
}

impl Server {
    pub(super) fn new(profile: UsenetProviderProfile, wire: Arc<Wire>) -> Arc<Self> {
        Arc::new(Self {
            profile,
            wire,
            queue: Mutex::default(),
            work: Notify::new(),
            credentials: tokio::sync::OnceCell::new(),
        })
    }

    pub(super) async fn article(self: &Arc<Self>, message_id: &str, may_wait: bool) -> Reply {
        let (reply, answer) = oneshot::channel();
        {
            let mut queue = self.queue.lock();
            if !may_wait && queue.is_awaiting_capacity {
                return Err(NntpError::CapacityUnavailable);
            }
            queue.pending.push_back(Request {
                message_id: message_id.to_string(),
                may_wait,
                is_retry: false,
                reply,
            });
            self.grow(&mut queue);
        }
        self.work.notify_one();
        answer.await.unwrap_or(Err(NntpError::Cancelled))
    }

    fn grow(self: &Arc<Self>, queue: &mut Queue) {
        if !queue.needs_worker(self.profile.max_connections as usize) {
            return;
        }
        queue.workers += 1;
        queue.dialing += 1;
        let server = self.clone();
        let mut workers = self.wire.workers.lock();
        while workers.try_join_next().is_some() {}
        workers.spawn(async move {
            let cancel = server.wire.cancel.clone();
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {}
                _ = server.serve() => {}
            }
        });
    }

    async fn serve(self: Arc<Self>) {
        let mut lease = None;
        loop {
            let held = match lease.take() {
                Some(held) => held,
                None => match self.capacity().await {
                    Some(held) => held,
                    None => return,
                },
            };
            let Some(link) = self.dial().await else {
                return;
            };
            if matches!(self.pump(link, &held).await, Exit::Leave) {
                return;
            }
            lease = Some(held);
        }
    }

    // Only a provider's only worker waits for capacity, the others leave the queue to it.
    // None ends the worker, which has then left the queue
    async fn capacity(&self) -> Option<ProviderConnectionLease> {
        if let Ok(Some(lease)) = self.wire.capacity.try_acquire(&self.profile) {
            return Some(lease);
        }
        {
            let mut queue = self.queue.lock();
            if queue.workers == 1 {
                let (patient, impatient): (VecDeque<_>, _) = queue
                    .pending
                    .drain(..)
                    .partition(|request| request.may_wait);
                for request in impatient {
                    request.answer(Err(NntpError::CapacityUnavailable));
                }
                queue.pending = patient;
            }
            if queue.workers > 1 || queue.pending.is_empty() {
                queue.workers -= 1;
                queue.dialing -= 1;
                return None;
            }
            queue.is_awaiting_capacity = true;
        }
        let lease = self.wire.capacity.acquire(&self.profile).await;
        let mut queue = self.queue.lock();
        queue.is_awaiting_capacity = false;
        lease
            .map_err(|error| {
                queue.workers -= 1;
                queue.dialing -= 1;
                queue.fail_all(&error);
            })
            .ok()
    }

    // None ends the worker, which has then left the queue
    async fn dial(self: &Arc<Self>) -> Option<Link> {
        let held = self.queue.lock().hold_until;
        let connected = self.connect().await;
        let mut queue = self.queue.lock();
        queue.dialing -= 1;
        match connected {
            Ok(mut connection) => {
                // A refusal that came while this login was under way still counts
                if queue.hold_until == held {
                    queue.hold_until = None;
                }
                self.grow(&mut queue);
                connection.meter(self.wire.throttle.clone(), self.wire.received.clone());
                self.wire.connections.fetch_add(1, Ordering::Relaxed);
                Some(Link {
                    connection,
                    connections: self.wire.connections.clone(),
                })
            }
            Err(error) => {
                queue.workers -= 1;
                if error.is_refused_login() {
                    queue.hold_until = Some(Instant::now() + LOGIN_HOLD);
                }
                if queue.workers == 0 {
                    queue.fail_all(&error);
                }
                None
            }
        }
    }

    async fn connect(&self) -> Result<NntpConnection, NntpError> {
        let credentials = self
            .credentials
            .get_or_try_init(|| self.wire.resolver.resolve(&self.profile.id))
            .await
            .map_err(|message| NntpError::Protocol { code: 0, message })?
            .clone();
        let proxy = self.wire.proxy.as_ref();
        NntpConnection::connect_with_proxy(&self.profile, credentials, proxy).await
    }

    async fn pump(&self, mut link: Link, lease: &ProviderConnectionLease) -> Exit {
        let mut window: VecDeque<Request> = VecDeque::new();
        let mut has_answered = false;
        // A connection that sat idle may be dead, so it leaves retries alone until it answers
        let mut is_stale = false;
        // Lets the other articles queue up before the first grab
        tokio::task::yield_now().await;
        loop {
            let mut batch = Vec::new();
            {
                let mut queue = self.queue.lock();
                queue.pending.retain(|request| !request.reply.is_closed());
                let share = (queue.pending.len() + queue.inflight).div_ceil(queue.workers.max(1));
                let room = share.min(PIPELINE_DEPTH).saturating_sub(window.len());
                let mut index = 0;
                while batch.len() < room && index < queue.pending.len() {
                    if is_stale && queue.pending[index].is_retry {
                        index += 1;
                    } else {
                        batch.extend(queue.pending.remove(index));
                    }
                }
                queue.inflight += batch.len();
                if window.is_empty() && batch.is_empty() {
                    if !queue.pending.is_empty() {
                        queue.dialing += 1;
                        return Exit::Redial;
                    }
                    queue.parked += 1;
                } else if !queue.pending.is_empty() {
                    self.work.notify_one();
                }
            }
            if window.is_empty() && batch.is_empty() {
                let is_wanted = tokio::select! {
                    biased;
                    _ = self.work.notified() => false,
                    _ = lease.wanted() => true,
                };
                let mut queue = self.queue.lock();
                queue.parked -= 1;
                if is_wanted && queue.pending.is_empty() {
                    queue.workers -= 1;
                    return Exit::Leave;
                }
                is_stale = has_answered;
                continue;
            }
            let ids = batch.iter().map(|request| request.message_id.as_str());
            let sent = if batch.is_empty() {
                Ok(())
            } else {
                link.connection.request_articles(ids).await
            };
            window.extend(batch);
            let answer = match sent {
                Ok(()) => link.connection.read_article().await,
                Err(error) => Err(error),
            };
            match answer {
                Ok(_) | Err(NntpError::ArticleUnavailable { .. }) => {
                    has_answered = true;
                    is_stale = false;
                    self.queue.lock().inflight -= 1;
                    if let Some(request) = window.pop_front() {
                        request.answer(answer);
                    }
                }
                Err(error) => return self.lose(window, error, has_answered),
            }
        }
    }

    // The oldest request takes the blame, the ones behind it go back to the queue
    fn lose(&self, mut window: VecDeque<Request>, error: NntpError, has_answered: bool) -> Exit {
        let mut queue = self.queue.lock();
        queue.inflight -= window.len();
        let oldest = window.pop_front();
        for request in window.into_iter().rev() {
            queue.pending.push_front(request);
        }
        if let Some(mut request) = oldest {
            if has_answered && error.is_dropped_idle() && !request.is_retry {
                request.is_retry = true;
                queue.pending.push_front(request);
            } else {
                request.answer(Err(error));
            }
        }
        if queue.pending.is_empty() {
            queue.workers -= 1;
            return Exit::Leave;
        }
        queue.dialing += 1;
        self.work.notify_one();
        Exit::Redial
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_login_at_a_time_finds_out_whether_a_full_plan_has_room() {
        let mut queue = Queue::default();
        for _ in 0..4 {
            let (reply, _) = oneshot::channel();
            queue.pending.push_back(Request {
                message_id: String::new(),
                may_wait: false,
                is_retry: false,
                reply,
            });
        }
        queue.workers = 1;
        queue.hold_until = Some(Instant::now() + LOGIN_HOLD);
        assert!(!queue.needs_worker(8), "held off beside a live connection");
        queue.hold_until = Some(Instant::now());
        assert!(queue.needs_worker(8));
        assert!(!queue.needs_worker(8), "a second probe in the same wait");
        queue.workers = 0;
        assert!(
            queue.needs_worker(8),
            "with no connection a login is always tried"
        );
    }
}
