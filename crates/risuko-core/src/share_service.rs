use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use qrcode::{Color, QrCode};
use risuko_http::Method;
use risuko_share::{FileMeta, SendInfo, ShareEnvelope, ShareManager};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::mpsc;

use crate::cloud_auth::CloudAuthClient;

mod remote;
mod transfer;

use remote::{fetch, Listed};
use transfer::Entry;
pub use transfer::{ShareDirection, ShareStatus, ShareTransfer};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedShareSession {
    pub share_id: String,
    pub device_code: String,
    pub ticket: Option<String>,
    pub files: Vec<FileMeta>,
    pub expires_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QrMatrix {
    pub width: usize,
    pub modules: Vec<bool>,
}

pub fn generate_qr_matrix(content: &str) -> Result<QrMatrix, String> {
    let code = QrCode::new(content.as_bytes()).map_err(|e| e.to_string())?;
    let width = code.width();
    let modules = code
        .into_colors()
        .into_iter()
        .map(|c| c == Color::Dark)
        .collect();
    Ok(QrMatrix { width, modules })
}

pub fn parse_share_input(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(url) = risuko_http::Url::parse(trimmed) {
        if let Some(segment) = url
            .path_segments()
            .and_then(|mut s| s.rfind(|p| !p.is_empty()))
        {
            return percent_encoding::percent_decode_str(segment)
                .decode_utf8_lossy()
                .to_ascii_uppercase();
        }
    }
    if let Some(rest) = trimmed
        .to_ascii_lowercase()
        .find("risuko://share/")
        .map(|idx| &trimmed[idx + "risuko://share/".len()..])
    {
        let seg = rest.split(['/', '?', '#']).next().unwrap_or("");
        if !seg.is_empty() {
            return percent_encoding::percent_decode_str(seg)
                .decode_utf8_lossy()
                .to_ascii_uppercase();
        }
    }
    trimmed.to_ascii_uppercase()
}

const CANCELLED: &str = "Share cancelled";

fn total_size(files: &[FileMeta]) -> Result<u64, String> {
    files
        .iter()
        .try_fold(0u64, |sum, file| sum.checked_add(file.size))
        .ok_or_else(|| "Total share size overflow".to_string())
}

pub struct ShareService {
    manager: Arc<ShareManager>,
    http: risuko_http::Client,
    entries: Mutex<Vec<Entry>>,
    // Share ids whose receive was given up while it waited for the sender
    cancelled_receives: Mutex<HashSet<String>>,
}

impl ShareService {
    pub fn new(cache_dir: PathBuf) -> (Arc<Self>, mpsc::UnboundedReceiver<ShareEnvelope>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let http = risuko_http::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("http client");
        let service = Arc::new(Self {
            manager: Arc::new(ShareManager::new(cache_dir, tx)),
            http,
            entries: Mutex::default(),
            cancelled_receives: Mutex::default(),
        });
        (service, rx)
    }

    fn entries(&self) -> MutexGuard<'_, Vec<Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn cancelled_receives(&self) -> MutexGuard<'_, HashSet<String>> {
        self.cancelled_receives
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn update<R>(&self, id: &str, change: impl FnOnce(&mut Entry) -> R) -> Option<R> {
        self.entries()
            .iter_mut()
            .find(|entry| entry.transfer.id == id)
            .map(change)
    }

    fn list(&self, transfer: ShareTransfer) {
        let entry = Entry {
            transfer,
            sample: None,
        };
        self.entries().insert(0, entry);
    }

    pub fn apply_event(&self, env: ShareEnvelope) {
        let now = risuko_util::now_ms();
        self.update(&env.id, |entry| entry.apply(env.event, now));
    }

    pub fn list_transfers(&self) -> Vec<ShareTransfer> {
        self.entries()
            .iter()
            .map(|entry| entry.transfer.clone())
            .collect()
    }

    pub async fn start_send(
        &self,
        auth: &CloudAuthClient,
        paths: Vec<PathBuf>,
        on_listed: impl FnOnce(),
    ) -> Result<ShareTransfer, String> {
        if auth.auth_headers().is_empty() {
            return Err("Login required".to_string());
        }
        let initial = ShareTransfer::new(ShareDirection::Send, ShareStatus::Preparing);
        let id = initial.id.clone();
        self.list(initial.clone());
        on_listed();

        match self.send_listed(auth, &id, paths).await {
            Ok(transfer) => Ok(transfer),
            Err(_) if self.is_cancelled_or_missing(&id) => Ok(ShareTransfer {
                status: ShareStatus::Cancelled,
                ..initial
            }),
            Err(message) => {
                self.update(&id, |entry| {
                    entry.transfer.status = ShareStatus::Error;
                    entry.transfer.error = Some(message.clone());
                });
                Err(message)
            }
        }
    }

    // Serves the files and lists them with the share server
    async fn send_listed(
        &self,
        auth: &CloudAuthClient,
        id: &str,
        paths: Vec<PathBuf>,
    ) -> Result<ShareTransfer, String> {
        let info = self
            .manager
            .start_send(id.to_string(), paths)
            .await
            .map_err(|error| error.to_string())?;
        let listed = self.publish(auth, id, &info).await;
        if listed.is_err() {
            self.manager.cancel(id).await;
        }
        listed
    }

    async fn publish(
        &self,
        auth: &CloudAuthClient,
        id: &str,
        info: &SendInfo,
    ) -> Result<ShareTransfer, String> {
        if self.is_cancelled_or_missing(id) {
            return Err(CANCELLED.to_string());
        }
        let total = total_size(&info.files)?;
        let request = self.request(auth, Method::POST, "/share").json(&json!({
            "direction": "send",
            "ticket": info.ticket,
            "files": info.files,
        }));
        let listed: Listed = fetch(request, "Share request failed")
            .await
            .map_err(|refusal| refusal.message)?;
        let share_id = listed.share_id.clone();
        let shown = self.update(id, |entry| {
            let transfer = &mut entry.transfer;
            (transfer.status != ShareStatus::Cancelled).then(|| {
                transfer.set_files(&info.files, total);
                transfer.share_id = listed.share_id;
                transfer.device_code = listed.device_code;
                transfer.url = listed.url;
                transfer.status = ShareStatus::Waiting;
                transfer.clone()
            })
        });
        if let Some(Some(transfer)) = shown {
            return Ok(transfer);
        }
        // Cancelled or removed while the server was being told
        if let Some(share_id) = share_id {
            let _ = self.delete_remote_share(auth, &share_id).await;
        }
        Err(CANCELLED.to_string())
    }

    pub fn cancel_pending_receive(&self, share_id: &str) {
        self.cancelled_receives()
            .insert(share_id.trim().to_string());
    }

    pub async fn start_receive(
        &self,
        auth: &CloudAuthClient,
        session: ResolvedShareSession,
        dest_dir: PathBuf,
    ) -> Result<ShareTransfer, String> {
        let (ticket, files) = match session.ticket {
            Some(ticket) => (ticket, session.files),
            None => self.wait_for_ticket(auth, &session.share_id).await?,
        };
        let mut transfer = ShareTransfer::new(ShareDirection::Receive, ShareStatus::Connecting);
        transfer.set_files(&files, total_size(&files)?);
        transfer.device_code = Some(session.device_code);
        transfer.share_id = Some(session.share_id);
        transfer.dest_dir = Some(dest_dir.to_string_lossy().into_owned());
        let id = transfer.id.clone();
        self.list(transfer.clone());

        if let Err(error) = self
            .manager
            .start_receive(id.clone(), ticket, dest_dir, files)
        {
            let message = error.to_string();
            self.update(&id, |entry| {
                entry.transfer.status = ShareStatus::Error;
                entry.transfer.error = Some(message.clone());
            });
            return Err(message);
        }
        Ok(transfer)
    }

    pub async fn cancel(&self, auth: &CloudAuthClient, id: &str) -> Result<(), String> {
        self.manager.cancel(id).await;
        let revoke = self.update(id, |entry| {
            entry.sample = None;
            let transfer = &mut entry.transfer;
            if !matches!(
                transfer.status,
                ShareStatus::Completed | ShareStatus::Terminated | ShareStatus::Error
            ) {
                transfer.status = ShareStatus::Cancelled;
            }
            // The share on the server belongs to whoever sends it
            match transfer.direction {
                ShareDirection::Send => transfer.share_id.clone(),
                ShareDirection::Receive => None,
            }
        });
        if let Some(Some(share_id)) = revoke {
            self.delete_remote_share(auth, &share_id).await?;
        }
        Ok(())
    }

    fn is_cancelled_or_missing(&self, id: &str) -> bool {
        self.update(id, |entry| entry.transfer.status == ShareStatus::Cancelled)
            .unwrap_or(true)
    }

    // Only takes the record off the list: stopping the transfer is `cancel_in_runtime`
    pub fn remove_transfer(&self, id: &str) {
        self.entries().retain(|entry| entry.transfer.id != id);
    }

    pub fn cancel_in_runtime(&self, rt: &tokio::runtime::Handle, id: &str) {
        let manager = self.manager.clone();
        let id = id.to_string();
        rt.spawn(async move { manager.cancel(&id).await });
    }
}

#[cfg(test)]
mod tests;
