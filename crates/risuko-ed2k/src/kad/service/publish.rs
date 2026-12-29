use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::stream::{FuturesUnordered, StreamExt};
use tokio_util::sync::CancellationToken;

use super::super::lookup::FOR_STORING;
use super::super::routing::KadId;
use super::super::rpc::Expect;
use super::super::wire::*;
use super::super::{now_ms, KadError};
use super::KadService;

const MAX_PUBLISH_NODES: usize = 10;
const PUBLISH_STORE_TIMEOUT: Duration = Duration::from_secs(10);

impl KadService {
    // stores our address for a file on the nodes closest to it and counts those that took it
    pub async fn publish_source(
        self: &Arc<Self>,
        file_hash: KadId,
        file_size: u64,
        tcp_port: u16,
        client_hash: KadId,
        cancel: CancellationToken,
    ) -> Result<usize, KadError> {
        if self.rpc.shutdown.is_cancelled() {
            return Err(KadError::Cancelled);
        }
        let _working = self.tasks.token();
        let deadline = Instant::now() + self.rpc.timing.deadline;
        if !self.routing_is_warm() {
            self.bootstrap(&cancel, deadline, |_| {}).await?;
        }
        let closest = self
            .walk(file_hash, FOR_STORING, None, &cancel, deadline)
            .await?
            .closest;
        let request = build_publish_source_request(
            &file_hash,
            &client_hash,
            &self.publish_tags(file_size, tcp_port),
        );
        let store_deadline = Instant::now() + PUBLISH_STORE_TIMEOUT;
        let mut stores: FuturesUnordered<_> = closest
            .into_iter()
            .take(MAX_PUBLISH_NODES)
            .map(|contact| {
                self.rpc.request(
                    contact.addr,
                    request.clone(),
                    Expect::Published(file_hash),
                    &cancel,
                    store_deadline,
                )
            })
            .collect();
        let mut stored = 0;
        while let Some(result) = stores.next().await {
            match result {
                Ok(_) => stored += 1,
                Err(KadError::Cancelled) => return Err(KadError::Cancelled),
                Err(_) => {}
            }
        }
        if stored > 0 {
            self.published_at_ms.store(now_ms(), Ordering::Relaxed);
        }
        Ok(stored)
    }

    fn publish_tags(&self, file_size: u64, tcp_port: u16) -> Vec<KadTag> {
        let large = crate::types::is_large_file(file_size);
        let mut tags = vec![
            KadTag::uint(TAG_SOURCE_TYPE, if large { 4 } else { 1 }),
            KadTag::uint(TAG_SOURCE_PORT, u64::from(tcp_port)),
        ];
        if let Some(port) = self.advertised_udp_port() {
            tags.push(KadTag::typed(
                TAG_SOURCE_UDP_PORT,
                u64::from(port),
                TAGTYPE_UINT16,
            ));
        }
        tags.push(KadTag::uint(TAG_FILESIZE, file_size));
        tags.push(KadTag::uint(TAG_ENCRYPTION, 0));
        tags
    }
}
