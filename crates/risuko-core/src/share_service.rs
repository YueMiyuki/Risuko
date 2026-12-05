use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use qrcode::{Color, QrCode};
use risuko_share::{FileMeta, PathKind, ShareEnvelope, ShareEvent, ShareManager};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::cloud_auth::CloudAuthClient;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShareDirection {
    Send,
    Receive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShareStatus {
    Preparing,
    Waiting,
    Connecting,
    Transferring,
    Completed,
    Terminated,
    Error,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareTransfer {
    pub id: String,
    pub direction: ShareDirection,
    pub status: ShareStatus,
    pub files: Vec<FileMeta>,
    pub device_code: Option<String>,
    pub url: Option<String>,
    pub share_id: Option<String>,
    pub path: String,
    pub transferred: u64,
    pub total: u64,
    pub speed_bps: f64,
    pub error: Option<String>,
    pub dest_dir: Option<String>,
    pub created_at: u64,
}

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

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn path_label(path: PathKind) -> &'static str {
    match path {
        PathKind::Direct => "direct",
        PathKind::Relay => "relay",
        PathKind::Mixed => "mixed",
        PathKind::Unknown => "unknown",
    }
}

struct SpeedSample {
    at_ms: u64,
    bytes: u64,
    speed: f64,
}

pub struct ShareService {
    manager: Arc<ShareManager>,
    http: risuko_http::Client,
    transfers: Mutex<Vec<ShareTransfer>>,
    speed_samples: Mutex<HashMap<String, SpeedSample>>,
}

impl ShareService {
    pub fn new(
        cache_dir: PathBuf,
        on_update: impl Fn() + Send + Sync + 'static,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<ShareEnvelope>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let manager = Arc::new(ShareManager::new(cache_dir, tx));
        let http = risuko_http::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("http client");
        let service = Arc::new(Self {
            manager,
            http,
            transfers: Mutex::new(Vec::new()),
            speed_samples: Mutex::new(HashMap::new()),
        });
        let _ = on_update;
        (service, rx)
    }

    pub fn apply_event(&self, env: ShareEnvelope) {
        let mut transfers = self.transfers.lock().unwrap_or_else(|e| e.into_inner());
        let Some(transfer) = transfers.iter_mut().find(|t| t.id == env.id) else {
            return;
        };
        match env.event {
            ShareEvent::Connected => {
                if transfer.status != ShareStatus::Transferring {
                    transfer.status = ShareStatus::Transferring;
                }
            }
            ShareEvent::Path { path } => {
                transfer.path = path_label(path).to_string();
            }
            ShareEvent::Progress { transferred, total } => {
                transfer.status = ShareStatus::Transferring;
                transfer.transferred = transferred;
                if total > 0 {
                    transfer.total = total;
                }
                let now = now_ms();
                let mut samples = self.speed_samples.lock().unwrap_or_else(|e| e.into_inner());
                let mut speed = transfer.speed_bps;
                if let Some(prev) = samples.get(&transfer.id) {
                    if now > prev.at_ms {
                        let dt = (now - prev.at_ms) as f64 / 1000.0;
                        let delta = transferred.saturating_sub(prev.bytes) as f64;
                        if dt >= 0.25 {
                            let instant = delta / dt;
                            speed = if speed > 0.0 {
                                speed * 0.6 + instant * 0.4
                            } else {
                                instant
                            };
                        } else {
                            speed = prev.speed;
                        }
                    }
                }
                samples.insert(
                    transfer.id.clone(),
                    SpeedSample {
                        at_ms: now,
                        bytes: transferred,
                        speed,
                    },
                );
                transfer.speed_bps = speed;
            }
            ShareEvent::Completed => {
                if transfer.total > 0
                    && transfer.transferred < transfer.total
                    && transfer.status != ShareStatus::Cancelled
                {
                    transfer.status = ShareStatus::Terminated;
                } else {
                    transfer.status = ShareStatus::Completed;
                    if transfer.total > 0 {
                        transfer.transferred = transfer.total;
                    }
                }
                if let Ok(mut s) = self.speed_samples.lock() {
                    s.remove(&transfer.id);
                }
            }
            ShareEvent::Terminated => {
                if transfer.status != ShareStatus::Cancelled {
                    transfer.status = ShareStatus::Terminated;
                }
                if let Ok(mut s) = self.speed_samples.lock() {
                    s.remove(&transfer.id);
                }
            }
            ShareEvent::Error { message } => {
                if transfer.status != ShareStatus::Cancelled
                    && transfer.total > 0
                    && transfer.transferred > 0
                    && transfer.transferred < transfer.total
                {
                    transfer.status = ShareStatus::Terminated;
                } else if transfer.status != ShareStatus::Cancelled {
                    transfer.status = ShareStatus::Error;
                }
                transfer.error = Some(message);
                if let Ok(mut s) = self.speed_samples.lock() {
                    s.remove(&transfer.id);
                }
            }
        }
    }

    pub fn list_transfers(&self) -> Vec<ShareTransfer> {
        self.transfers.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub async fn start_send(
        &self,
        auth: &CloudAuthClient,
        paths: Vec<PathBuf>,
    ) -> Result<ShareTransfer, String> {
        let headers = auth.auth_headers();
        if headers.is_empty() {
            return Err("Login required".to_string());
        }
        let id = uuid::Uuid::new_v4().to_string();
        let initial = ShareTransfer {
            id: id.clone(),
            direction: ShareDirection::Send,
            status: ShareStatus::Preparing,
            files: Vec::new(),
            device_code: None,
            url: None,
            share_id: None,
            path: "unknown".to_string(),
            transferred: 0,
            total: 0,
            speed_bps: 0.0,
            error: None,
            dest_dir: None,
            created_at: now_ms(),
        };
        self.transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(0, initial);

        let info = match self.manager.start_send(id.clone(), paths).await {
            Ok(info) => info,
            Err(e) => {
                let msg = e.to_string();
                self.mark_error(&id, msg.clone());
                return Err(msg);
            }
        };

        let total: u64 = info
            .files
            .iter()
            .try_fold(0u64, |acc, f| acc.checked_add(f.size))
            .ok_or_else(|| "Total share size overflow".to_string())?;
        let mut req = self.http.post(format!("{}/share", auth.server_url()));
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let resp = match req
            .json(&json!({
                "direction": "send",
                "ticket": info.ticket,
                "files": info.files,
            }))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                let msg = e.to_string();
                self.mark_error(&id, msg.clone());
                let _ = self.manager.cancel(&id).await;
                return Err(msg);
            }
        };
        let status = resp.status();
        let data: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            let msg = data
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Share request failed")
                .to_string();
            self.mark_error(&id, msg.clone());
            let _ = self.manager.cancel(&id).await;
            return Err(msg);
        }

        let mut transfers = self.transfers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = transfers.iter_mut().find(|t| t.id == id) {
            t.files = info.files;
            t.total = total;
            t.share_id = data
                .get("shareId")
                .and_then(Value::as_str)
                .map(str::to_string);
            t.device_code = data
                .get("deviceCode")
                .and_then(Value::as_str)
                .map(str::to_string);
            t.url = data.get("url").and_then(Value::as_str).map(str::to_string);
            t.status = ShareStatus::Waiting;
            return Ok(t.clone());
        }
        Err("Transfer missing".to_string())
    }

    pub async fn resolve_by_code(
        &self,
        auth: &CloudAuthClient,
        raw_input: &str,
    ) -> Result<ResolvedShareSession, String> {
        let code = parse_share_input(raw_input);
        let headers = auth.auth_headers();
        if headers.is_empty() {
            return Err("Login required".to_string());
        }
        let encoded =
            percent_encoding::utf8_percent_encode(&code, percent_encoding::NON_ALPHANUMERIC);
        let url = format!("{}/share/code/{encoded}", auth.server_url());
        let mut req = self.http.get(&url);
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(body
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Share code not found")
                .to_string());
        }
        serde_json::from_value(body).map_err(|e| e.to_string())
    }

    pub async fn resolve_by_id(
        &self,
        auth: &CloudAuthClient,
        share_id: &str,
    ) -> Result<ResolvedShareSession, String> {
        let headers = auth.auth_headers();
        if headers.is_empty() {
            return Err("Login required".to_string());
        }
        let encoded = percent_encoding::utf8_percent_encode(
            share_id.trim(),
            percent_encoding::NON_ALPHANUMERIC,
        );
        let url = format!("{}/share/{encoded}?format=json", auth.server_url());
        let mut req = self.http.get(&url);
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(body
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Share session not found")
                .to_string());
        }
        serde_json::from_value(body).map_err(|e| e.to_string())
    }

    pub async fn start_receive(
        &self,
        auth: &CloudAuthClient,
        session: ResolvedShareSession,
        dest_dir: PathBuf,
    ) -> Result<ShareTransfer, String> {
        let mut ticket = session.ticket.clone();
        let mut files = session.files.clone();
        if ticket.is_none() {
            for _ in 0..60 {
                if let Ok(polled) = self.resolve_by_id(auth, &session.share_id).await {
                    if polled.ticket.is_some() {
                        ticket = polled.ticket;
                        files = polled.files;
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
        let ticket = ticket.ok_or("Timed out waiting for the sender")?;
        let id = uuid::Uuid::new_v4().to_string();
        let total: u64 = files
            .iter()
            .try_fold(0u64, |acc, f| acc.checked_add(f.size))
            .ok_or_else(|| "Total share size overflow".to_string())?;
        let entry = ShareTransfer {
            id: id.clone(),
            direction: ShareDirection::Receive,
            status: ShareStatus::Connecting,
            files: files.clone(),
            device_code: Some(session.device_code),
            url: None,
            share_id: Some(session.share_id),
            path: "unknown".to_string(),
            transferred: 0,
            total,
            speed_bps: 0.0,
            error: None,
            dest_dir: Some(dest_dir.to_string_lossy().into_owned()),
            created_at: now_ms(),
        };
        self.transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(0, entry.clone());

        if let Err(e) = self
            .manager
            .start_receive(id.clone(), ticket, dest_dir, files)
        {
            let msg = e.to_string();
            self.mark_error(&id, msg.clone());
            return Err(msg);
        }
        Ok(entry)
    }

    pub async fn cancel(&self, auth: &CloudAuthClient, id: &str) {
        let _ = self.manager.cancel(id).await;
        let share_id = {
            let mut transfers = self.transfers.lock().unwrap_or_else(|e| e.into_inner());
            let mut sid = None;
            if let Some(t) = transfers.iter_mut().find(|t| t.id == id) {
                sid = t.share_id.clone();
                if !matches!(
                    t.status,
                    ShareStatus::Completed | ShareStatus::Terminated | ShareStatus::Error
                ) {
                    t.status = ShareStatus::Cancelled;
                }
            }
            sid
        };
        if let Ok(mut s) = self.speed_samples.lock() {
            s.remove(id);
        }
        if let Some(sid) = share_id {
            let headers = auth.auth_headers();
            if !headers.is_empty() {
                let encoded = percent_encoding::utf8_percent_encode(
                    sid.trim(),
                    percent_encoding::NON_ALPHANUMERIC,
                );
                let mut req = self
                    .http
                    .delete(format!("{}/share/{encoded}", auth.server_url()));
                for (k, v) in headers {
                    req = req.header(k, v);
                }
                let _ = req.send().await;
            }
        }
    }

    pub fn remove_transfer(&self, id: &str) {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            self.cancel_in_runtime(&handle, id);
        }
        if let Ok(mut s) = self.speed_samples.lock() {
            s.remove(id);
        }
        if let Ok(mut transfers) = self.transfers.lock() {
            transfers.retain(|t| t.id != id);
        }
    }

    pub fn cancel_in_runtime(&self, rt: &tokio::runtime::Handle, id: &str) {
        let mgr = self.manager.clone();
        let id_owned = id.to_string();
        rt.spawn(async move {
            let _ = mgr.cancel(&id_owned).await;
        });
    }

    fn mark_error(&self, id: &str, msg: String) {
        if let Ok(mut transfers) = self.transfers.lock() {
            if let Some(t) = transfers.iter_mut().find(|t| t.id == id) {
                t.status = ShareStatus::Error;
                t.error = Some(msg);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_share_codes_and_generates_qr() {
        assert_eq!(parse_share_input("risuko://share/ab12cd"), "AB12CD");
        assert_eq!(parse_share_input("https://risuko.app/share/xy99"), "XY99");
        assert_eq!(parse_share_input(" 123456 "), "123456");
        let qr = generate_qr_matrix("https://risuko.app/share/AB12CD").unwrap();
        assert!(qr.width >= 21);
        assert_eq!(qr.modules.len(), qr.width * qr.width);
    }
}
