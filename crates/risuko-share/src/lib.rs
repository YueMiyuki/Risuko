mod node;
mod publish;
mod receive;
mod recovery;
mod send;
mod staging;
#[cfg(test)]
mod test_support;
mod util;
mod volume;

use crate::{
    node::{bind_endpoint, remove_dir_all_retrying, stale_dirs},
    receive::{is_valid_transfer_id, run_receive, ReceiveFinishGuard, ReceiveHandle},
    recovery::{reclaim_abandoned_staging_record, staging_record_files},
    send::{unique_send_blobs_dir, ActiveTransfer, PrepareGuard, PreparingMap},
    util::CancelSignal,
};
use anyhow::Result;
use iroh::Endpoint;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc::UnboundedSender;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileMeta {
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PathKind {
    Direct,
    Relay,
    Mixed,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ShareEvent {
    Connected,
    Path { path: PathKind },
    Progress { transferred: u64, total: u64 },
    Completed,
    Terminated,
    Error { message: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareEnvelope {
    pub id: String,
    #[serde(flatten)]
    pub event: ShareEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendInfo {
    pub ticket: String,
    pub files: Vec<FileMeta>,
}

pub struct ShareManager {
    data_dir: PathBuf,
    events: UnboundedSender<ShareEnvelope>,
    active: Arc<Mutex<HashMap<String, ActiveTransfer>>>,
    receives: Arc<Mutex<HashMap<String, ReceiveHandle>>>,
    preparing: PreparingMap,
}

impl ShareManager {
    pub fn new(data_dir: PathBuf, events: UnboundedSender<ShareEnvelope>) -> Self {
        let stale = stale_dirs(&data_dir);
        let stale_records = staging_record_files(&data_dir);
        if !stale.is_empty() || !stale_records.is_empty() {
            std::thread::spawn(move || {
                for dir in stale {
                    let _ = std::fs::remove_dir_all(dir);
                }
                for record in stale_records {
                    reclaim_abandoned_staging_record(&record);
                }
            });
        }
        Self {
            data_dir,
            events,
            active: Arc::new(Mutex::new(HashMap::new())),
            receives: Arc::new(Mutex::new(HashMap::new())),
            preparing: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn start_send(&self, id: String, paths: Vec<PathBuf>) -> Result<SendInfo> {
        self.start_send_with(id, paths, bind_endpoint).await
    }

    async fn start_send_with<F, Fut>(
        &self,
        id: String,
        paths: Vec<PathBuf>,
        bind: F,
    ) -> Result<SendInfo>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<Endpoint>> + Send + 'static,
    {
        anyhow::ensure!(is_valid_transfer_id(&id), "invalid transfer id");
        anyhow::ensure!(!paths.is_empty(), "no files selected");
        let (generation, blobs_dir) = unique_send_blobs_dir(&self.data_dir, &id);
        let cancel = Arc::new(CancelSignal::new());
        if let Some((_, prev)) = self
            .preparing
            .lock()
            .unwrap()
            .insert(id.clone(), (generation, cancel.clone()))
        {
            prev.cancel();
        }
        let prepare_guard = PrepareGuard {
            preparing: self.preparing.clone(),
            id: id.clone(),
            generation,
            cancel: cancel.clone(),
        };
        let result = self
            .start_send_inner(id, paths, generation, blobs_dir.clone(), cancel, bind)
            .await;
        drop(prepare_guard);
        if result.is_err() {
            remove_dir_all_retrying(&blobs_dir).await;
        }
        result
    }

    pub fn start_receive(
        &self,
        id: String,
        ticket: String,
        dest_dir: PathBuf,
        files: Vec<FileMeta>,
    ) -> Result<()> {
        anyhow::ensure!(is_valid_transfer_id(&id), "invalid transfer id");
        let blobs_dir = self.data_dir.join(format!("recv-{id}"));
        let cancel = Arc::new(CancelSignal::new());
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        let events = self.events.clone();
        let receives = self.receives.clone();

        {
            let mut guard = self.receives.lock().unwrap();
            if guard.contains_key(&id) {
                anyhow::bail!("transfer id already active");
            }
            guard.insert(
                id.clone(),
                ReceiveHandle {
                    cancel: cancel.clone(),
                    done: done_rx,
                },
            );
        }

        let cancel_for_task = cancel.clone();
        let cancel_for_check = cancel;
        let id_for_task = id;
        let dir_for_task = blobs_dir;
        let data_dir_for_task = self.data_dir.clone();

        tokio::spawn(async move {
            let _finish = ReceiveFinishGuard {
                receives,
                id: id_for_task.clone(),
                done: done_tx,
            };
            let result = run_receive(
                &data_dir_for_task,
                &dir_for_task,
                &ticket,
                &dest_dir,
                &files,
                &id_for_task,
                &events,
                cancel_for_task,
            )
            .await;

            remove_dir_all_retrying(&dir_for_task).await;

            match result {
                Ok(()) => {
                    let _ = events.send(ShareEnvelope {
                        id: id_for_task.clone(),
                        event: ShareEvent::Completed,
                    });
                }
                Err(err) => {
                    let message = err.to_string();
                    if !cancel_for_check.is_cancelled() && message != "cancelled" {
                        let _ = events.send(ShareEnvelope {
                            id: id_for_task.clone(),
                            event: ShareEvent::Error { message },
                        });
                    }
                }
            }
        });
        Ok(())
    }

    pub async fn cancel(&self, id: &str) {
        if let Some((_, signal)) = self.preparing.lock().unwrap().get(id) {
            signal.cancel();
        }
        let transfer = self.active.lock().unwrap().remove(id);
        if let Some(transfer) = transfer {
            transfer.shutdown().await;
        }
        let recv = {
            let guard = self.receives.lock().unwrap();
            guard
                .get(id)
                .map(|handle| (handle.cancel.clone(), handle.done.clone()))
        };
        if let Some((cancel, mut done)) = recv {
            cancel.cancel();
            let _ = done.wait_for(|&finished| finished).await;
        }
    }
}
