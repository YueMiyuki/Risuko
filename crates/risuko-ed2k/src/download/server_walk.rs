use std::future::Future;
use std::net::SocketAddrV4;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use risuko_util::sync::Mutex;
use tokio::time::{interval, sleep, sleep_until, Duration, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use super::scheduler::Scheduler;
use super::sources::{Candidate, Origin};
use crate::kad::{KadLookup, KadLookupStatus, KadService, KadState};
use crate::protocol::{build_get_sources, ServerEvent};
use crate::server::{ServerConnection, SERVER_LOGIN_TIMEOUT};
use crate::server_list::server_list;
use crate::storage::Store;
use crate::types::{client_id_to_ip, is_high_id};

const SERVER_REASK_INTERVAL: Duration = Duration::from_secs(800);
pub(super) const SERVER_DWELL: Duration =
    Duration::from_millis(if cfg!(test) { 300 } else { 300_000 });
pub(super) const SERVER_PASS_PAUSE: Duration =
    Duration::from_millis(if cfg!(test) { 600 } else { 300_000 });
const SERVER_FALLBACK_WAIT: Duration = Duration::from_secs(30);
const KAD_FALLBACK_WAIT: Duration = Duration::from_secs(45);
const MAX_IDLE_PASSES: u32 = 3;
const KAD_RELOOKUP_INTERVAL: Duration = Duration::from_secs(30 * 60);
const KAD_IDLE_RELOOKUP_DELAY: Duration = Duration::from_secs(5 * 60);
const KAD_IDLE_CHECK_INTERVAL: Duration = Duration::from_secs(15);

// why a server is left
enum Left {
    // connected for a while without learning of any source
    NoSources,
    Lost(String),
}

pub(super) struct ServerWalk {
    pub file_hash: [u8; 16],
    pub file_size: u64,
    pub client_hash: [u8; 16],
    pub login_hash: [u8; 16],
    pub client_port: u16,
    pub kad_udp_port: Option<u16>,
    pub servers: Vec<String>,
    pub proxy: risuko_http::ProxyConnector,
    pub store: Arc<Store>,
    pub scheduler: Arc<Scheduler>,
    pub cancel: CancellationToken,
    pub speed: Arc<AtomicU64>,
    pub connections: Arc<AtomicU32>,
}

impl ServerWalk {
    // returns once the file is complete, the task is stopped or no source is left
    pub async fn run(
        &self,
        kad: Option<Arc<KadService>>,
        kad_status: &Mutex<Option<KadLookupStatus>>,
        stop_kad: CancellationToken,
    ) -> Result<(), String> {
        let server_up = AtomicBool::new(false);
        let kad_running = AtomicBool::new(kad.is_some());
        if kad.is_none() {
            kad_status.lock().get_or_insert(KadLookupStatus {
                state: KadState::Disabled,
                ..KadLookupStatus::default()
            });
        }
        let outcome = async {
            let outcome = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => Err("cancelled".to_string()),
                _ = self.store.completed() => Ok(()),
                error = async {
                    let error = self.visit_servers(&server_up).await;
                    self.wait_for_peers(&kad_running).await;
                    error
                } => if self.store.is_complete() { Ok(()) } else { Err(error) },
                never = self.report_progress(&server_up) => match never {},
            };
            stop_kad.cancel();
            outcome
        };
        let search = async {
            if let Some(service) = &kad {
                self.search_kad(service, kad_status, &kad_running, &stop_kad)
                    .await;
            }
        };
        tokio::join!(outcome, search).0
    }

    async fn report_progress(&self, server_up: &AtomicBool) -> std::convert::Infallible {
        let mut tick = interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut previous = self.store.lock().completed_length();
        loop {
            tick.tick().await;
            let completed = self.store.lock().completed_length();
            self.speed
                .store(completed.saturating_sub(previous), Ordering::Relaxed);
            previous = completed;
            let connections =
                self.scheduler.sessions() as u32 + u32::from(server_up.load(Ordering::Relaxed));
            self.connections.store(connections, Ordering::Relaxed);
        }
    }

    // goes round the server list for as long as that turns up sources
    async fn visit_servers(&self, server_up: &AtomicBool) -> String {
        let servers = server_list(&self.servers);
        let mut last_error = String::from("No servers available");
        let mut logged_in = false;
        let mut idle_passes = 0;
        loop {
            let mut kept = false;
            for entry in &servers {
                tracing::info!("[ed2k] Trying server {} ({})", entry.name, entry.addr);
                let login = ServerConnection::login(
                    entry.addr,
                    self.login_hash,
                    self.client_port,
                    self.kad_udp_port,
                    &self.proxy,
                );
                let server = match login.await {
                    Ok(server) => server,
                    Err(e) => {
                        tracing::warn!("[ed2k] {}: {e}", entry.name);
                        last_error = e;
                        continue;
                    }
                };
                server_up.store(true, Ordering::Relaxed);
                self.connections
                    .store(self.scheduler.sessions() as u32 + 1, Ordering::Relaxed);
                let may_leave = servers.len() > 1;
                let left = self
                    .session(server, entry.addr, may_leave, &mut logged_in)
                    .await;
                server_up.store(false, Ordering::Relaxed);
                match left {
                    Left::NoSources => {
                        kept = true;
                        last_error = "No sources found".to_string();
                    }
                    Left::Lost(reason) => {
                        tracing::warn!("[ed2k] Server {} session ended: {reason}", entry.name);
                        last_error = reason;
                    }
                }
            }
            if !logged_in {
                return last_error;
            }
            let idle = !kept && self.scheduler.is_idle();
            idle_passes = if idle { idle_passes + 1 } else { 0 };
            if idle_passes >= MAX_IDLE_PASSES {
                return last_error;
            }
            tracing::info!("[ed2k] All servers tried, starting over later");
            sleep(SERVER_PASS_PAUSE).await;
        }
    }

    async fn session(
        &self,
        mut server: ServerConnection,
        addr: SocketAddrV4,
        may_leave: bool,
        logged_in: &mut bool,
    ) -> Left {
        let get_sources = build_get_sources(&self.file_hash);
        let mut client_id = None;
        let mut reask = interval(SERVER_REASK_INTERVAL);
        reask.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let login_deadline = sleep(SERVER_LOGIN_TIMEOUT);
        let dwell = sleep(SERVER_DWELL);
        tokio::pin!(login_deadline, dwell);
        let mut dwelled = false;
        loop {
            tokio::select! {
                event = server.recv() => match event {
                    Ok(ServerEvent::Connected { client_id: id, .. }) => {
                        let kind = if is_high_id(id) { "High" } else { "Low" };
                        tracing::info!("[ed2k] Got client ID {id} ({kind})");
                        client_id = Some(id);
                        *logged_in = true;
                        if let Err(e) = server.send(&get_sources).await {
                            return Left::Lost(e);
                        }
                    }
                    Ok(ServerEvent::FoundSources { file_hash, sources }) => {
                        if file_hash == self.file_hash {
                            tracing::info!("[ed2k] Found {} sources", sources.len());
                            self.submit(&sources, client_id.unwrap_or(0), addr);
                        }
                    }
                    Ok(ServerEvent::Message(text)) => {
                        tracing::info!("[ed2k] Server message: {text}");
                    }
                    Ok(ServerEvent::Status { users, files }) => {
                        tracing::info!("[ed2k] Server: {users} users, {files} files");
                    }
                    Ok(ServerEvent::CallbackRequested(_)) => {}
                    Err(reason) => return Left::Lost(format!("Server disconnected: {reason}")),
                },
                _ = reask.tick() => {
                    if client_id.is_some() {
                        if let Err(e) = server.send(&get_sources).await {
                            return Left::Lost(e);
                        }
                    }
                }
                _ = &mut login_deadline, if client_id.is_none() => {
                    return Left::Lost("Server login timed out".to_string());
                }
                _ = &mut dwell, if may_leave && !dwelled => {
                    dwelled = true;
                    if !self.scheduler.found_source() {
                        return Left::NoSources;
                    }
                }
            }
        }
    }

    // low IDs cannot be dialled, and one of the sources may be ourselves
    fn submit(&self, sources: &[(u32, u16)], client_id: u32, server: SocketAddrV4) {
        for &(id, port) in sources {
            if !is_high_id(id) || (id, port) == (client_id, self.client_port) {
                continue;
            }
            let origin = Origin::Server {
                client_id,
                addr: server,
            };
            let addr = SocketAddrV4::new(client_id_to_ip(id), port);
            self.scheduler.submit(Candidate::new(addr, origin));
        }
    }

    // after the servers are used up, as long as peers or a Kad lookup may still deliver
    async fn wait_for_peers(&self, kad_running: &AtomicBool) {
        tracing::info!("[ed2k] All servers tried, waiting for active peers to finish");
        let wait = match kad_running.load(Ordering::Relaxed) {
            true => KAD_FALLBACK_WAIT,
            false => SERVER_FALLBACK_WAIT,
        };
        let deadline = Instant::now() + wait;
        loop {
            let late = !kad_running.load(Ordering::Relaxed) || Instant::now() >= deadline;
            if late && self.scheduler.is_idle() {
                return;
            }
            tokio::select! {
                _ = self.scheduler.progressed.notified() => {}
                _ = sleep_until(deadline), if !late => {}
            }
        }
    }

    async fn search_kad(
        &self,
        service: &Arc<KadService>,
        status: &Mutex<Option<KadLookupStatus>>,
        running: &AtomicBool,
        cancel: &CancellationToken,
    ) {
        let lookup = || {
            let lookup = service.lookup_sources(
                self.file_hash,
                self.file_size,
                Some(self.client_hash),
                cancel.clone(),
            );
            collect_kad_sources(lookup, &self.scheduler, status, self.client_hash)
        };
        let searched = || {
            running.store(false, Ordering::Relaxed);
            self.scheduler.progressed.notify_one();
        };
        repeat_lookups(
            lookup,
            || self.scheduler.is_idle(),
            running,
            searched,
            cancel,
        )
        .await;
    }
}

async fn collect_kad_sources(
    lookup: KadLookup,
    scheduler: &Scheduler,
    kad_status: &Mutex<Option<KadLookupStatus>>,
    our_hash: [u8; 16],
) {
    let KadLookup {
        mut sources,
        mut status,
    } = lookup;
    let mut has_sources = true;
    let mut has_status = true;
    while has_sources || has_status {
        tokio::select! {
            source = sources.recv(), if has_sources => match source {
                Some(source) if source.client_hash == our_hash => {}
                Some(source) => {
                    scheduler.submit(Candidate::new(source.addr, Origin::Kad));
                }
                None => has_sources = false,
            },
            changed = status.changed(), if has_status => match changed {
                Ok(()) => *kad_status.lock() = Some(status.borrow().clone()),
                Err(_) => has_status = false,
            },
        }
    }
    *kad_status.lock() = Some(status.borrow().clone());
}

fn relookup_due(finished: Instant, idle_since: Option<Instant>, now: Instant) -> bool {
    now >= finished + KAD_RELOOKUP_INTERVAL
        || idle_since.is_some_and(|since| now >= since.max(finished) + KAD_IDLE_RELOOKUP_DELAY)
}

// looks again after a long while, sooner when the download has had nothing to do
async fn repeat_lookups<F: Future<Output = ()>>(
    mut lookup: impl FnMut() -> F,
    is_idle: impl Fn() -> bool,
    running: &AtomicBool,
    searched: impl Fn(),
    cancel: &CancellationToken,
) {
    while !cancel.is_cancelled() {
        running.store(true, Ordering::Relaxed);
        lookup().await;
        searched();
        let finished = Instant::now();
        let mut idle_since = None;
        let mut check = interval(KAD_IDLE_CHECK_INTERVAL);
        check.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = check.tick() => {}
            }
            let now = Instant::now();
            idle_since = is_idle().then(|| idle_since.unwrap_or(now));
            if relookup_due(finished, idle_since, now) {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_kad_lookup_follows_the_interval_or_sustained_idleness() {
        let finished = Instant::now();
        let after = |wait| finished + wait;
        assert!(!relookup_due(
            finished,
            None,
            after(KAD_IDLE_RELOOKUP_DELAY)
        ));
        assert!(relookup_due(finished, None, after(KAD_RELOOKUP_INTERVAL)));
        assert!(relookup_due(
            finished,
            Some(finished),
            after(KAD_IDLE_RELOOKUP_DELAY)
        ));
        assert!(!relookup_due(
            finished,
            Some(after(Duration::from_secs(60))),
            after(KAD_IDLE_RELOOKUP_DELAY)
        ));
    }
}
