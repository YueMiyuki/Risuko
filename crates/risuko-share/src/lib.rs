mod node;
mod publish;
mod receive;
mod send;
mod stage;
#[cfg(test)]
mod test_support;
mod util;

use crate::{
    node::stale_dirs,
    send::Sending,
    util::{is_valid_transfer_id, Cancel, Reporter},
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use tokio::sync::{mpsc::UnboundedSender, watch};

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

enum Transfer {
    Preparing(Cancel),
    Sending(Sending),
    Receiving {
        cancel: Cancel,
        // Closes when the receive has cleaned up after itself
        done: watch::Receiver<()>,
    },
}

type Transfers = Arc<Mutex<HashMap<String, Transfer>>>;

fn lock(transfers: &Transfers) -> MutexGuard<'_, HashMap<String, Transfer>> {
    transfers.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct ShareManager {
    data_dir: PathBuf,
    events: UnboundedSender<ShareEnvelope>,
    transfers: Transfers,
}

impl ShareManager {
    // Also removes, in the background, what a crashed run left behind
    pub fn new(data_dir: PathBuf, events: UnboundedSender<ShareEnvelope>) -> Self {
        let stores = stale_dirs(&data_dir);
        let records = stage::records(&data_dir);
        if !stores.is_empty() || !records.is_empty() {
            std::thread::spawn(move || {
                for dir in stores {
                    let _ = std::fs::remove_dir_all(dir);
                }
                for record in records {
                    stage::recover(&record);
                }
            });
        }
        Self {
            data_dir,
            events,
            transfers: Transfers::default(),
        }
    }

    fn reporter(&self, id: &str) -> Reporter {
        Reporter::new(id, self.events.clone())
    }

    pub fn start_receive(
        &self,
        id: String,
        ticket: String,
        dest_dir: PathBuf,
        files: Vec<FileMeta>,
    ) -> Result<()> {
        anyhow::ensure!(is_valid_transfer_id(&id), "invalid transfer id");
        let cancel = Cancel::default();
        let (done_tx, done) = watch::channel(());
        {
            let mut transfers = lock(&self.transfers);
            anyhow::ensure!(!transfers.contains_key(&id), "transfer id already active");
            let cancel = cancel.clone();
            transfers.insert(id.clone(), Transfer::Receiving { cancel, done });
        }
        let job = receive::Job {
            data_dir: self.data_dir.clone(),
            ticket,
            dest_dir,
            files,
            report: self.reporter(&id),
            cancel,
        };
        let finished = Finished {
            transfers: self.transfers.clone(),
            id,
            _done: done_tx,
        };
        tokio::spawn(async move {
            let _finished = finished;
            job.run().await;
        });
        Ok(())
    }

    pub async fn cancel(&self, id: &str) {
        let (sending, receiving) = {
            let mut transfers = lock(&self.transfers);
            match transfers.get(id) {
                Some(Transfer::Receiving { cancel, done }) => {
                    cancel.cancel();
                    (None, Some(done.clone()))
                }
                Some(Transfer::Preparing(_) | Transfer::Sending(_)) => (transfers.remove(id), None),
                None => (None, None),
            }
        };
        match sending {
            Some(Transfer::Preparing(cancel)) => cancel.cancel(),
            Some(Transfer::Sending(sending)) => sending.shutdown().await,
            Some(Transfer::Receiving { .. }) | None => {}
        }
        if let Some(mut done) = receiving {
            while done.changed().await.is_ok() {}
        }
    }
}

// Forgets a receive however its task ends
struct Finished {
    transfers: Transfers,
    id: String,
    _done: watch::Sender<()>,
}

impl Drop for Finished {
    fn drop(&mut self) {
        lock(&self.transfers).remove(&self.id);
    }
}
