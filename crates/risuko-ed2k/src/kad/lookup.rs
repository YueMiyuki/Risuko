use std::collections::HashSet;
use std::net::SocketAddrV4;
use std::sync::Arc;
use std::time::Instant;

use futures_util::future::{BoxFuture, FutureExt};
use futures_util::stream::{FuturesUnordered, StreamExt};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use super::routing::{self, Contact, KadId, NodeId};
use super::rpc::Expect;
use super::shortlist::{NodeState, Shortlist, MAX_QUERIES};
use super::wire::*;
use super::{KadError, KadLookupStatus, KadService, KadState};

const MAX_SOURCE_QUERIES: usize = 32;
const MAX_SOURCES: usize = 300;
const MAX_SOURCE_RESPONSE_PACKETS: usize = 6;

// how many contacts a node is asked for, which is also the kind of the lookup
pub(super) const FOR_SOURCES: u8 = 2;
pub(super) const FOR_STORING: u8 = 4;

#[derive(Debug, Clone)]
pub struct KadSource {
    pub client_hash: KadId,
    pub addr: SocketAddrV4,
}

// both channels close when the lookup is over
pub struct KadLookup {
    pub sources: mpsc::Receiver<KadSource>,
    pub status: watch::Receiver<KadLookupStatus>,
}

// the source half of a lookup
pub(super) struct SourceSearch {
    file_size: u64,
    client_hash: Option<KadId>,
    queries: usize,
    seen_ids: HashSet<KadId>,
    seen_addrs: HashSet<SocketAddrV4>,
    status: KadLookupStatus,
    status_out: watch::Sender<KadLookupStatus>,
    sources: mpsc::Sender<KadSource>,
}

impl SourceSearch {
    fn publish(&self) {
        let _ = self.status_out.send(self.status.clone());
    }

    async fn deliver(
        &mut self,
        target: KadId,
        packets: Vec<KadPacket>,
        cancel: &CancellationToken,
        stopped: &CancellationToken,
    ) -> Result<(), KadError> {
        let records = packets
            .iter()
            .filter(|packet| packet.opcode == OP_SEARCH_RES)
            .filter_map(|packet| parse_source_search_response(&packet.payload).ok())
            .filter(|(answered, _)| *answered == target)
            .flat_map(|(_, sources)| sources);
        for record in records {
            if record.id == [0; 16] || Some(record.id) == self.client_hash {
                continue;
            }
            let Some(addr) = usable_source(&record) else {
                continue;
            };
            if self.status.discovered_sources >= MAX_SOURCES {
                break;
            }
            if !self.seen_ids.insert(record.id) || !self.seen_addrs.insert(addr) {
                continue;
            }
            let source = KadSource {
                client_hash: record.id,
                addr,
            };
            let sent = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(KadError::Cancelled),
                _ = stopped.cancelled() => return Err(KadError::Cancelled),
                sent = self.sources.send(source) => sent,
            };
            sent.map_err(|_| KadError::Cancelled)?;
            self.status.discovered_sources += 1;
            self.publish();
        }
        Ok(())
    }
}

fn usable_source(record: &KadSourceRecord) -> Option<SocketAddrV4> {
    let addr = record.direct_addr()?;
    (addr.port() != 0 && routing::is_public_ipv4(*addr.ip())).then_some(addr)
}

enum Reply {
    Routing(NodeId, Result<KadPacket, KadError>),
    Sources(Result<Vec<KadPacket>, KadError>),
}

pub(super) struct Walked {
    pub closest: Vec<Contact>,
    deadline_hit: bool,
}

fn contact_limit(kind: u8) -> usize {
    if kind == FOR_SOURCES {
        2
    } else {
        32
    }
}

impl KadService {
    // asks ever closer nodes about `target`, and the close ones for sources when searching
    pub(super) async fn walk(
        self: &Arc<Self>,
        target: KadId,
        kind: u8,
        mut search: Option<&mut SourceSearch>,
        cancel: &CancellationToken,
        deadline: Instant,
    ) -> Result<Walked, KadError> {
        let known = self.closest_known(NodeId(target), MAX_QUERIES)?;
        let mut shortlist = Shortlist::new(target, known);
        let mut inflight: FuturesUnordered<BoxFuture<'_, Reply>> = FuturesUnordered::new();
        let mut routing_inflight = 0;
        let mut source_inflight = 0;
        let mut deadline_hit = false;
        let rpc = &self.rpc;
        loop {
            if rpc.is_cancelled(cancel) {
                return Err(KadError::Cancelled);
            }
            let in_time = Instant::now() < deadline;
            if !in_time && !deadline_hit {
                deadline_hit = shortlist.has_unqueried();
            }
            while in_time && routing_inflight < routing::ALPHA {
                let Some(contact) = shortlist.next_unqueried() else {
                    break;
                };
                routing_inflight += 1;
                if let Some(search) = &mut search {
                    search.status.queried_nodes = shortlist.queried;
                    search.publish();
                }
                let request = build_routing_request(kind, &target, &contact.id.0);
                let expect = Expect::Routing {
                    target,
                    max_contacts: contact_limit(kind),
                };
                let work = async move {
                    let reply = rpc.request(contact.addr, request, expect, cancel, deadline);
                    Reply::Routing(contact.id, reply.await)
                };
                inflight.push(work.boxed());
            }
            while let Some(search) = search.as_mut().filter(|search| {
                in_time && source_inflight < routing::ALPHA && search.queries < MAX_SOURCE_QUERIES
            }) {
                let Some(contact) = shortlist.next_to_ask_for_sources(routing_inflight == 0) else {
                    break;
                };
                search.queries += 1;
                source_inflight += 1;
                let request = build_source_search_request(&target, search.file_size, 0);
                let work = async move {
                    let replies = rpc.collect(
                        contact.addr,
                        &request,
                        Expect::Sources(target),
                        MAX_SOURCE_RESPONSE_PACKETS,
                        cancel,
                        deadline,
                    );
                    Reply::Sources(replies.await)
                };
                inflight.push(work.boxed());
            }
            let Some(reply) = inflight.next().await else {
                break;
            };
            match reply {
                Reply::Routing(id, reply) => {
                    routing_inflight -= 1;
                    match reply {
                        Ok(packet) => {
                            shortlist.set_state(id, NodeState::Responded);
                            for contact in self.learn_referrals(&packet, contact_limit(kind)) {
                                shortlist.add(contact);
                            }
                        }
                        Err(KadError::Cancelled) => return Err(KadError::Cancelled),
                        Err(_) => {
                            shortlist.set_state(id, NodeState::Failed);
                            self.mark_failed(id);
                        }
                    }
                }
                Reply::Sources(replies) => {
                    source_inflight -= 1;
                    match (replies, &mut search) {
                        (Ok(packets), Some(search)) => {
                            search
                                .deliver(target, packets, cancel, &rpc.shutdown)
                                .await?;
                        }
                        (Err(KadError::Cancelled), _) => return Err(KadError::Cancelled),
                        _ => {}
                    }
                }
            }
        }
        if rpc.is_cancelled(cancel) {
            return Err(KadError::Cancelled);
        }
        Ok(Walked {
            closest: shortlist.closest_responded(),
            deadline_hit,
        })
    }

    pub fn lookup_sources(
        self: &Arc<Self>,
        file_hash: KadId,
        file_size: u64,
        client_hash: Option<KadId>,
        cancel: CancellationToken,
    ) -> KadLookup {
        self.lookup_with_capacity(file_hash, file_size, client_hash, cancel, MAX_SOURCES)
    }

    pub(super) fn lookup_with_capacity(
        self: &Arc<Self>,
        file_hash: KadId,
        file_size: u64,
        client_hash: Option<KadId>,
        cancel: CancellationToken,
        capacity: usize,
    ) -> KadLookup {
        let (sources, sources_out) = mpsc::channel(capacity);
        let (status_out, status) = watch::channel(KadLookupStatus::default());
        let lookup = KadLookup {
            sources: sources_out,
            status,
        };
        if self.rpc.shutdown.is_cancelled() {
            status_out.send_modify(|status| status.state = KadState::Stopped);
            return lookup;
        }
        let search = SourceSearch {
            file_size,
            client_hash,
            queries: 0,
            seen_ids: HashSet::new(),
            seen_addrs: HashSet::new(),
            status: KadLookupStatus::default(),
            status_out,
            sources,
        };
        let service = self.clone();
        self.tasks
            .spawn(async move { service.run_lookup(file_hash, search, cancel).await });
        lookup
    }

    async fn run_lookup(
        self: Arc<Self>,
        file_hash: KadId,
        mut search: SourceSearch,
        cancel: CancellationToken,
    ) {
        let deadline = Instant::now() + self.rpc.timing.deadline;
        let result = if self.rpc.is_cancelled(&cancel) {
            Err(KadError::Cancelled)
        } else {
            self.find_sources(file_hash, &mut search, &cancel, deadline)
                .await
        };
        match result {
            Ok(()) => {
                search.status.state = KadState::Ready;
                self.finish_lookup(KadState::Ready, None);
            }
            Err(KadError::Cancelled) => search.status.state = KadState::Stopped,
            Err(error) => {
                let timed_out = matches!(
                    &error,
                    KadError::Io(e) if e.kind() == std::io::ErrorKind::TimedOut
                ) || Instant::now() >= deadline;
                let state = match timed_out {
                    true => KadState::Timeout,
                    false => KadState::Error,
                };
                search.status.state = state;
                search.status.error = Some(error.to_string());
                self.finish_lookup(state, search.status.error.clone());
            }
        }
        search.publish();
    }

    async fn find_sources(
        self: &Arc<Self>,
        file_hash: KadId,
        search: &mut SourceSearch,
        cancel: &CancellationToken,
        deadline: Instant,
    ) -> Result<(), KadError> {
        let warm = self.routing_is_warm();
        self.begin_lookup();
        if !warm {
            self.bootstrap(cancel, deadline, |contacts| {
                search.status.contacts = contacts;
                search.publish();
            })
            .await?;
        }
        search.status.state = KadState::Searching;
        search.publish();
        let walked = self
            .walk(file_hash, FOR_SOURCES, Some(search), cancel, deadline)
            .await?;
        if walked.deadline_hit && search.status.discovered_sources == 0 {
            return Err(KadError::timed_out("Kad lookup deadline exceeded"));
        }
        Ok(())
    }
}
