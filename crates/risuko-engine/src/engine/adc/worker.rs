use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use super::net::Security;
use super::peer::{Peer, PeerError};
use super::proto;
use crate::engine::segmented::{blockcheck, rate_since, Exit, Part, Wording, Writer};

const WORDING: Wording = Wording {
    stalled: "the peer stopped sending",
    closed: "the peer closed the connection mid-file",
};

#[cfg(test)]
pub(super) static TREES_ACCEPTED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

pub(super) struct Shared {
    pub part: Part,
    pub proxy: risuko_http::ProxyConnector,
    pub tth: String,
    pub cid: String,
    pub segment: AtomicU64,
    // The file is all there but its hash is wrong
    pub suspect: AtomicBool,
    pub body_timeout: Duration,
}

impl Shared {
    pub(super) fn segment(&self) -> u64 {
        self.segment.load(Ordering::Relaxed)
    }

    pub(super) fn finished(&self) -> bool {
        if !self.part.plan.lock().complete() {
            return false;
        }
        if self.part.checks.known() {
            self.part.checks.all_verified()
        } else {
            !self.suspect.load(Ordering::Relaxed)
        }
    }

    pub(super) fn has_work(&self) -> bool {
        self.part
            .plan
            .lock()
            .find(self.segment(), None, None)
            .is_some()
            || (self.suspect.load(Ordering::Relaxed) && !self.part.checks.known())
    }

    fn offer_leaves(&self, bytes: &[u8]) {
        let Some(root) = proto::base32_hash(&self.tth) else {
            return;
        };
        let Some(leaves) = blockcheck::parse_leaves(bytes, self.part.size, &root) else {
            return;
        };
        let count = leaves.hashes.len();
        let Some(block) = self.part.checks.offer(leaves, &self.part.file()) else {
            return;
        };
        let base = self.segment();
        if base >= block {
            self.segment.store(base - base % block, Ordering::Relaxed);
        }
        tracing::debug!(
            blocks = count,
            block_bytes = block,
            "ADC hash tree accepted"
        );
        #[cfg(test)]
        TREES_ACCEPTED.fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) struct Target {
    pub sender: u32,
    pub sid: String,
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub token: String,
    pub rate: Option<u64>,
}

pub(super) struct Report {
    pub sid: String,
    pub exit: Exit,
    pub served: bool,
    pub rate: Option<u64>,
}

pub(super) async fn work(shared: Arc<Shared>, mut target: Target) -> Report {
    let mut served = false;
    let exit = serve(&shared, &mut target, &mut served).await;
    Report {
        exit: exit.err().unwrap_or(Exit::Idle),
        sid: target.sid,
        served,
        rate: target.rate,
    }
}

async fn serve(shared: &Shared, target: &mut Target, served: &mut bool) -> Result<(), Exit> {
    let part = &shared.part;
    let opened = tokio::select! {
        () = part.cancel.cancelled() => return Err(Exit::Cancelled),
        opened = Peer::open(
            &shared.proxy,
            &target.host,
            target.port,
            &target.security,
            &shared.cid,
            &target.token,
        ) => opened,
    };
    let mut peer = opened.map_err(exit_for)?;
    let mut writer = part.writer().await?;
    if !part.checks.known() {
        learn_tree(shared, &mut peer).await?;
    }
    loop {
        if part.cancel.is_cancelled() {
            return Err(Exit::Cancelled);
        }
        let claimed = part
            .plan
            .lock()
            .claim_paced(target.rate, shared.segment(), None, None);
        let Some(claim) = claimed else {
            return Ok(());
        };
        let mut received = 0;
        let started = Instant::now();
        let result = fetch(shared, &mut peer, &mut writer, claim, &mut received).await;
        if received > 0 {
            target.rate = Some(rate_since(received, started));
        }
        let settled = part
            .settle(&mut writer, claim, received, target.sender)
            .await;
        match (result, settled) {
            (Err(Exit::Cancelled), _) => return Err(Exit::Cancelled),
            (_, Err(exit)) | (Err(exit), Ok(())) => return Err(exit),
            (Ok(()), Ok(())) => *served = true,
        }
    }
}

async fn learn_tree(shared: &Shared, peer: &mut Peer) -> Result<(), Exit> {
    let part = &shared.part;
    let fetched = tokio::select! {
        () = part.cancel.cancelled() => return Err(Exit::Cancelled),
        fetched = peer.leaves(&shared.tth, blockcheck::MAX_TREE_BYTES) => fetched,
    };
    match fetched {
        Ok(bytes) => shared.offer_leaves(&bytes),
        Err(PeerError::NotAvailable | PeerError::Refused(_)) => {}
        Err(error) => return Err(exit_for(error)),
    }
    part.verify_exit().await?;
    // a finished file that fails its hash and has no tree to locate the damage starts over
    if !part.checks.known() && shared.suspect.swap(false, Ordering::Relaxed) {
        part.start_over();
    }
    Ok(())
}

fn exit_for(error: PeerError) -> Exit {
    match error {
        PeerError::SlotsFull => Exit::Busy(None),
        PeerError::NotAvailable => Exit::Gone("the user no longer shares this file".into()),
        PeerError::Refused(reason) | PeerError::Failed(reason) => Exit::Failed(reason),
    }
}

async fn fetch(
    shared: &Shared,
    peer: &mut Peer,
    writer: &mut Writer,
    (start, end): (u64, u64),
    received: &mut u64,
) -> Result<(), Exit> {
    let part = &shared.part;
    let granted = tokio::select! {
        () = part.cancel.cancelled() => return Err(Exit::Cancelled),
        granted = peer.request(&shared.tth, start, end - start) => granted.map_err(exit_for)?,
    };
    writer.seek(start).await?;
    let idle = shared.body_timeout;
    writer
        .copy(part, peer.body(), granted, idle, &WORDING, received)
        .await
}
