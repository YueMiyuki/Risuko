use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use risuko_http::BoxedIo;
use tokio::io::AsyncWriteExt;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::connect::CONNECT_TIMEOUT;
use crate::error::SlskError;
use crate::server::{ipv4, peer_port};
use crate::session::Inner;
use crate::waiters::lock;
use crate::wire::{read_frame, Reader, Writer};

const PARENT_HANDSHAKE: Duration = Duration::from_secs(30);
const PARENT_IDLE: Duration = Duration::from_secs(5 * 60);
const SEARCH: u8 = 3;

#[derive(Default)]
pub(crate) struct Distributed {
    has_parent: AtomicBool,
    is_looking: AtomicBool,
    cancel: Mutex<CancellationToken>,
}

impl Distributed {
    fn drop_parent(&self) {
        std::mem::take(&mut *lock(&self.cancel)).cancel();
    }
}

impl Inner {
    pub fn announce_root(&self) {
        self.send_server(Writer::new().bool(true).frame32(71));
        self.send_server(Writer::new().u32(0).frame32(126));
        self.send_server(Writer::new().str(self.username()).frame32(127));
    }

    pub fn rejoin_as_root(&self) {
        if !self.distributed.has_parent.load(Ordering::Acquire) {
            self.distributed.drop_parent();
            self.announce_root();
        }
    }

    pub fn leave_distributed(&self) {
        self.distributed.drop_parent();
        self.distributed.has_parent.store(false, Ordering::Release);
        self.send_server(Writer::new().bool(false).frame32(71));
    }

    pub fn on_possible_parents(self: &Arc<Self>, reader: &mut Reader<'_>) -> Result<(), SlskError> {
        let distributed = &self.distributed;
        if !self.is_sharing() || distributed.has_parent.load(Ordering::Acquire) {
            return Ok(());
        }
        let count = reader.count(12)?;
        let mut candidates = Vec::new();
        for _ in 0..count.min(10) {
            reader.str()?;
            let ip = reader.u32()?;
            let port = peer_port(reader.u32()?);
            if let Some(port) = port.filter(|_| ip != 0) {
                candidates.push(SocketAddr::new(ipv4(ip), port));
            }
        }
        if !candidates.is_empty() && !distributed.is_looking.swap(true, Ordering::AcqRel) {
            let cancel = lock(&distributed.cancel).clone();
            self.spawn(self.clone().follow_parent(candidates, cancel));
        }
        Ok(())
    }

    async fn follow_parent(
        self: Arc<Self>,
        candidates: Vec<SocketAddr>,
        cancel: CancellationToken,
    ) {
        let lost = cancel.run_until_cancelled(self.try_parents(&candidates));
        let lost = lost.await.unwrap_or(false);
        // The parent may have answered between our leaving and this task noticing
        if cancel.is_cancelled() {
            self.distributed.has_parent.store(false, Ordering::Release);
        }
        self.distributed.is_looking.store(false, Ordering::Release);
        if lost && !cancel.is_cancelled() && self.is_sharing() {
            self.announce_root();
        }
    }

    // True when a parent was found and then lost
    async fn try_parents(self: &Arc<Self>, candidates: &[SocketAddr]) -> bool {
        for &address in candidates {
            if !self.is_sharing() {
                break;
            }
            let Ok(mut stream) = self.connect_direct(address).await else {
                continue;
            };
            let greeting = Writer::new().str(self.username()).str("D").u32(0).frame8(1);
            let greeted = timeout(CONNECT_TIMEOUT, stream.write_all(&greeting)).await;
            if !matches!(greeted, Ok(Ok(()))) {
                continue;
            }
            self.listen_to_parent(&mut stream).await;
            if self.distributed.has_parent.swap(false, Ordering::AcqRel) {
                return true;
            }
        }
        false
    }

    async fn listen_to_parent(self: &Arc<Self>, stream: &mut BoxedIo) {
        loop {
            let wait = if self.distributed.has_parent.load(Ordering::Acquire) {
                PARENT_IDLE
            } else {
                PARENT_HANDSHAKE
            };
            let Ok(Ok(frame)) = timeout(wait, read_frame(stream)).await else {
                return;
            };
            let Some((&code, payload)) = frame.split_first() else {
                continue;
            };
            if self
                .on_parent_message(code, &mut Reader::new(payload))
                .is_err()
            {
                return;
            }
        }
    }

    fn on_parent_message(
        self: &Arc<Self>,
        code: u8,
        reader: &mut Reader<'_>,
    ) -> Result<(), SlskError> {
        match code {
            SEARCH => self.on_distributed_search(reader)?,
            4 => {
                let level = reader.u32()?;
                if !self.distributed.has_parent.swap(true, Ordering::AcqRel) {
                    self.send_server(Writer::new().bool(false).frame32(71));
                }
                self.send_server(Writer::new().u32(level.saturating_add(1)).frame32(126));
            }
            5 => {
                let root = reader.str()?;
                self.send_server(Writer::new().str(&root).frame32(127));
            }
            93 => self.on_embedded_message(reader)?,
            _ => {}
        }
        Ok(())
    }

    pub fn on_embedded_message(self: &Arc<Self>, reader: &mut Reader<'_>) -> Result<(), SlskError> {
        if reader.u8()? == SEARCH {
            self.on_distributed_search(reader)?;
        }
        Ok(())
    }

    fn on_distributed_search(self: &Arc<Self>, reader: &mut Reader<'_>) -> Result<(), SlskError> {
        reader.u32()?;
        let user = reader.str()?;
        let token = reader.u32()?;
        let query = reader.str()?;
        self.on_search_request(user, token, query);
        Ok(())
    }
}
