use crate::{
    lock,
    node::watch_path,
    util::{Cancel, Reporter},
    ShareEvent, Transfer, Transfers,
};
use iroh::{Endpoint, EndpointId};
use iroh_blobs::{
    provider::events::{ProviderMessage, RequestUpdate},
    BlobFormat,
};
use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};
use tokio::{sync::mpsc, task::JoinSet};

#[derive(Default)]
pub(super) struct Sent {
    pub total: u64,
    pub finished: u64,
    pub current: u64,
    pub last_emit: Option<Instant>,
}

impl Sent {
    fn transferred(&self) -> u64 {
        (self.finished + self.current).min(self.total)
    }
}

// Follows one request of the receiver. A collection is sent as its hash list and name list first
pub(super) async fn follow_request(
    mut updates: irpc::channel::mpsc::Receiver<RequestUpdate>,
    metadata_blobs: u64,
    report: Reporter,
    sent: Arc<Mutex<Sent>>,
) {
    let (mut metadata_bytes, mut done, mut blob_size) = (0, 0, 0);
    while let Ok(Some(update)) = updates.recv().await {
        let mut sent = sent.lock().unwrap_or_else(PoisonError::into_inner);
        let mut is_final = false;
        match update {
            RequestUpdate::Started(blob) => {
                done += std::mem::take(&mut blob_size);
                if blob.index < metadata_blobs {
                    metadata_bytes += blob.size;
                } else {
                    blob_size = blob.size;
                }
                sent.current = done;
            }
            RequestUpdate::Progress(progress) => {
                sent.current = done + progress.end_offset.min(blob_size);
            }
            RequestUpdate::Completed(completed) => {
                sent.finished += completed
                    .stats
                    .payload_bytes_sent
                    .saturating_sub(metadata_bytes);
                sent.current = 0;
                is_final = true;
            }
            RequestUpdate::Aborted(_) => break,
        }
        let (transferred, total) = (sent.transferred(), sent.total);
        report.progress(&mut sent.last_emit, transferred, total, is_final);
    }
}

// Turns what the blob provider says into share events
pub(super) struct Provider {
    pub transfers: Transfers,
    pub cancel: Cancel,
    pub endpoint: Endpoint,
    pub report: Reporter,
    pub total: u64,
    pub format: BlobFormat,
}

impl Provider {
    // A share is for one receiver: it ends when the first one to ask for data disconnects
    pub async fn run(self, mut messages: mpsc::Receiver<ProviderMessage>) {
        let sent = Arc::new(Mutex::new(Sent {
            total: self.total,
            ..Sent::default()
        }));
        let mut peer: Option<EndpointId> = None;
        let mut is_connected = false;
        let mut path = None;
        let mut requests = JoinSet::new();
        while let Some(message) = messages.recv().await {
            let (updates, metadata_blobs) = match message {
                ProviderMessage::ClientConnected(message) => {
                    peer = message.endpoint_id;
                    continue;
                }
                ProviderMessage::ClientConnectedNotify(message) => {
                    peer = message.endpoint_id;
                    continue;
                }
                ProviderMessage::GetRequestReceivedNotify(message) => {
                    let metadata = match self.format {
                        BlobFormat::HashSeq => 2,
                        BlobFormat::Raw => 0,
                    };
                    (message.rx, metadata)
                }
                ProviderMessage::GetManyRequestReceivedNotify(message) => (message.rx, 0),
                ProviderMessage::ConnectionClosed(_) if is_connected => break,
                _ => continue,
            };
            if !is_connected {
                is_connected = true;
                self.report.send(ShareEvent::Connected);
                path = peer
                    .map(|remote| watch_path(self.endpoint.clone(), remote, self.report.clone()));
            }
            while requests.try_join_next().is_some() {}
            requests.spawn(follow_request(
                updates,
                metadata_blobs,
                self.report.clone(),
                sent.clone(),
            ));
        }
        drop(path);
        if !is_connected {
            return;
        }
        let transferred = sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .transferred();
        if transferred >= self.total {
            let total = self.total;
            self.report.send(ShareEvent::Progress {
                transferred: total,
                total,
            });
            self.report.send(ShareEvent::Completed);
        } else {
            self.report.send(ShareEvent::Terminated);
        }
        self.close();
    }

    fn close(&self) {
        let mut transfers = lock(&self.transfers);
        let id = self.report.id();
        if matches!(transfers.get(id), Some(Transfer::Sending(it)) if it.cancel.is_same(&self.cancel))
        {
            if let Some(Transfer::Sending(sending)) = transfers.remove(id) {
                tokio::spawn(sending.shutdown());
            }
        }
    }
}
