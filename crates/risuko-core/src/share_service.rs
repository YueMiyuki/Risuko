use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
    pub file_count: usize,
    pub first_file: Option<String>,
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
    risuko_util::now_ms()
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
    cancelled_receives: Mutex<HashSet<String>>,
}

impl ShareService {
    pub fn new(cache_dir: PathBuf) -> (Arc<Self>, mpsc::UnboundedReceiver<ShareEnvelope>) {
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
            cancelled_receives: Mutex::new(HashSet::new()),
        });
        (service, rx)
    }

    pub fn apply_event(&self, env: ShareEnvelope) {
        self.apply_event_at(env, now_ms());
    }

    fn apply_event_at(&self, env: ShareEnvelope, now: u64) {
        let mut transfers = self.transfers.lock().unwrap_or_else(|e| e.into_inner());
        let Some(transfer) = transfers.iter_mut().find(|t| t.id == env.id) else {
            return;
        };
        if transfer.status == ShareStatus::Cancelled {
            return;
        }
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
                let mut samples = self.speed_samples.lock().unwrap_or_else(|e| e.into_inner());
                let mut speed = transfer.speed_bps;
                let should_insert = match samples.get(&transfer.id) {
                    None => true,
                    Some(prev) => {
                        if now > prev.at_ms {
                            let dt = (now - prev.at_ms) as f64 / 1000.0;
                            if dt >= 0.25 {
                                let delta = transferred.saturating_sub(prev.bytes) as f64;
                                let instant = delta / dt;
                                speed = if speed > 0.0 {
                                    speed * 0.6 + instant * 0.4
                                } else {
                                    instant
                                };
                                true
                            } else {
                                speed = prev.speed;
                                false
                            }
                        } else {
                            speed = prev.speed;
                            false
                        }
                    }
                };
                if should_insert {
                    samples.insert(
                        transfer.id.clone(),
                        SpeedSample {
                            at_ms: now,
                            bytes: transferred,
                            speed,
                        },
                    );
                }
                transfer.speed_bps = speed;
            }
            ShareEvent::Completed => {
                if transfer.total > 0 && transfer.transferred < transfer.total {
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
                transfer.status = ShareStatus::Terminated;
                if let Ok(mut s) = self.speed_samples.lock() {
                    s.remove(&transfer.id);
                }
            }
            ShareEvent::Error { message } => {
                if transfer.total > 0
                    && transfer.transferred > 0
                    && transfer.transferred < transfer.total
                {
                    transfer.status = ShareStatus::Terminated;
                } else {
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
        on_listed: impl FnOnce(),
    ) -> Result<ShareTransfer, String> {
        let headers = auth.auth_headers();
        if headers.is_empty() {
            return Err("Login required".to_string());
        }
        let id = risuko_util::format_uuid_v4(rand::random());
        let initial = ShareTransfer {
            id: id.clone(),
            direction: ShareDirection::Send,
            status: ShareStatus::Preparing,
            file_count: 0,
            first_file: None,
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
        let cancelled = ShareTransfer {
            status: ShareStatus::Cancelled,
            ..initial.clone()
        };
        self.transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(0, initial);
        on_listed();

        let sent = self.send_listed(auth, headers, id.clone(), paths).await;
        if sent.is_err() && self.is_cancelled_or_missing(&id) {
            return Ok(cancelled);
        }
        sent
    }

    async fn send_listed(
        &self,
        auth: &CloudAuthClient,
        headers: Vec<(&'static str, String)>,
        id: String,
        paths: Vec<PathBuf>,
    ) -> Result<ShareTransfer, String> {
        let info = match self.manager.start_send(id.clone(), paths).await {
            Ok(info) => info,
            Err(e) => {
                let msg = e.to_string();
                self.mark_error(&id, msg.clone());
                return Err(msg);
            }
        };

        if self.is_cancelled_or_missing(&id) {
            let _ = self.manager.cancel(&id).await;
            return Err("Share cancelled".to_string());
        }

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

        let share_id = data
            .get("shareId")
            .and_then(Value::as_str)
            .map(str::to_string);
        let outcome = {
            let mut transfers = self.transfers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(t) = transfers.iter_mut().find(|t| t.id == id) {
                if t.status == ShareStatus::Cancelled {
                    Err("Share cancelled".to_string())
                } else {
                    t.file_count = info.files.len();
                    t.first_file = info.files.first().map(|f| f.name.clone());
                    t.total = total;
                    t.share_id = share_id.clone();
                    t.device_code = data
                        .get("deviceCode")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    t.url = data.get("url").and_then(Value::as_str).map(str::to_string);
                    t.status = ShareStatus::Waiting;
                    Ok(t.clone())
                }
            } else {
                Err("Transfer missing".to_string())
            }
        };
        if outcome.is_err() {
            let _ = self.manager.cancel(&id).await;
            if let Some(sid) = share_id {
                let _ = self.delete_remote_share(auth, &sid).await;
            }
        }
        outcome
    }

    pub fn cancel_pending_receive(&self, share_id: &str) {
        if let Ok(mut guard) = self.cancelled_receives.lock() {
            guard.insert(share_id.trim().to_string());
        }
    }

    pub async fn resolve_by_code(
        &self,
        auth: &CloudAuthClient,
        raw_input: &str,
    ) -> Result<ResolvedShareSession, String> {
        let code = parse_share_input(raw_input);
        let headers = auth.auth_headers();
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
        self.resolve_by_id_status(auth, share_id)
            .await
            .map_err(|(_, msg)| msg)
    }

    async fn resolve_by_id_status(
        &self,
        auth: &CloudAuthClient,
        share_id: &str,
    ) -> Result<ResolvedShareSession, (Option<u16>, String)> {
        let headers = auth.auth_headers();
        if headers.is_empty() {
            return Err((Some(401), "Login required".to_string()));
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
        let resp = req.send().await.map_err(|e| (None, e.to_string()))?;
        let status = resp.status();
        let code = status.as_u16();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err((
                Some(code),
                body.get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("Share session not found")
                    .to_string(),
            ));
        }
        serde_json::from_value(body).map_err(|e| (None, e.to_string()))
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
            if let Ok(mut guard) = self.cancelled_receives.lock() {
                guard.remove(&session.share_id);
            }
            for _ in 0..60 {
                if self
                    .cancelled_receives
                    .lock()
                    .ok()
                    .is_some_and(|g| g.contains(&session.share_id))
                {
                    return Err("Share cancelled".to_string());
                }
                match self.resolve_by_id_status(auth, &session.share_id).await {
                    Ok(polled) => {
                        if polled.ticket.is_some() {
                            ticket = polled.ticket;
                            files = polled.files;
                            break;
                        }
                    }
                    Err((Some(code), msg)) if (400..=499).contains(&code) && code != 429 => {
                        return Err(msg);
                    }
                    Err(_) => {}
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
        let ticket = ticket.ok_or("Timed out waiting for the sender")?;
        let id = risuko_util::format_uuid_v4(rand::random());
        let total: u64 = files
            .iter()
            .try_fold(0u64, |acc, f| acc.checked_add(f.size))
            .ok_or_else(|| "Total share size overflow".to_string())?;
        let entry = ShareTransfer {
            id: id.clone(),
            direction: ShareDirection::Receive,
            status: ShareStatus::Connecting,
            file_count: files.len(),
            first_file: files.first().map(|f| f.name.clone()),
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

    pub async fn cancel(&self, auth: &CloudAuthClient, id: &str) -> Result<(), String> {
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
            self.delete_remote_share(auth, &sid).await?;
        }
        Ok(())
    }

    async fn delete_remote_share(&self, auth: &CloudAuthClient, sid: &str) -> Result<(), String> {
        let headers = auth.auth_headers();
        if headers.is_empty() {
            return Err("Not signed in to revoke remote share".to_string());
        }
        let encoded =
            percent_encoding::utf8_percent_encode(sid.trim(), percent_encoding::NON_ALPHANUMERIC);
        let mut req = self
            .http
            .delete(format!("{}/share/{encoded}", auth.server_url()));
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        if resp.status().is_success() || resp.status() == risuko_http::StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(format!(
                "Failed to revoke share (HTTP {})",
                resp.status().as_u16()
            ))
        }
    }

    fn is_cancelled_or_missing(&self, id: &str) -> bool {
        let transfers = self.transfers.lock().unwrap_or_else(|e| e.into_inner());
        match transfers.iter().find(|t| t.id == id) {
            Some(t) => t.status == ShareStatus::Cancelled,
            None => true,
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
                if t.status != ShareStatus::Cancelled {
                    t.status = ShareStatus::Error;
                    t.error = Some(msg);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_transfer(id: &str, status: ShareStatus) -> ShareTransfer {
        ShareTransfer {
            id: id.into(),
            direction: ShareDirection::Send,
            status,
            file_count: 0,
            first_file: None,
            device_code: None,
            url: None,
            share_id: None,
            path: "unknown".into(),
            transferred: 0,
            total: 10_000,
            speed_bps: 0.0,
            error: None,
            dest_dir: None,
            created_at: 0,
        }
    }

    #[test]
    fn parses_share_codes_and_generates_qr() {
        assert_eq!(parse_share_input("risuko://share/ab12cd"), "AB12CD");
        assert_eq!(parse_share_input("https://risuko.app/share/xy99"), "XY99");
        assert_eq!(parse_share_input(" 123456 "), "123456");
        let qr = generate_qr_matrix("https://risuko.app/share/AB12CD").unwrap();
        assert!(qr.width >= 21);
        assert_eq!(qr.modules.len(), qr.width * qr.width);
    }

    #[test]
    fn computes_speed_over_100ms_progress_ticks() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _rx) = ShareService::new(dir.path().to_path_buf());
        svc.transfers
            .lock()
            .unwrap()
            .push(test_transfer("t1", ShareStatus::Connecting));

        for (i, ts) in [1_000u64, 1_100, 1_200, 1_300].into_iter().enumerate() {
            svc.apply_event_at(
                ShareEnvelope {
                    id: "t1".into(),
                    event: ShareEvent::Progress {
                        transferred: ((i + 1) * 1_000) as u64,
                        total: 10_000,
                    },
                },
                ts,
            );
        }
        let t = svc.list_transfers().into_iter().next().unwrap();
        assert!(
            (t.speed_bps - 10_000.0).abs() < 1e-3,
            "speed={}",
            t.speed_bps
        );

        svc.apply_event_at(
            ShareEnvelope {
                id: "t1".into(),
                event: ShareEvent::Progress {
                    transferred: 5_000,
                    total: 10_000,
                },
            },
            1_400,
        );
        let t2 = svc.list_transfers().into_iter().next().unwrap();
        assert!((t2.speed_bps - 10_000.0).abs() < 1e-3);
    }

    #[test]
    fn cancelled_transfer_ignores_subsequent_events() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _rx) = ShareService::new(dir.path().to_path_buf());
        svc.transfers
            .lock()
            .unwrap()
            .push(test_transfer("c1", ShareStatus::Cancelled));

        for event in [
            ShareEvent::Connected,
            ShareEvent::Path {
                path: PathKind::Direct,
            },
            ShareEvent::Progress {
                transferred: 5_000,
                total: 10_000,
            },
            ShareEvent::Completed,
            ShareEvent::Terminated,
            ShareEvent::Error {
                message: "boom".into(),
            },
        ] {
            svc.apply_event_at(
                ShareEnvelope {
                    id: "c1".into(),
                    event,
                },
                2_000,
            );
        }
        let t = svc.list_transfers().into_iter().next().unwrap();
        assert_eq!(t.status, ShareStatus::Cancelled);
        assert_eq!(t.path, "unknown");
        assert_eq!(t.transferred, 0);
        assert_eq!(t.error, None);
    }

    #[tokio::test]
    async fn listed_transfers_summarize_their_files() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _rx) = ShareService::new(dir.path().join("cache"));
        let auth = CloudAuthClient::new("http://127.0.0.1:1".into(), None);
        let session = ResolvedShareSession {
            share_id: "sid".into(),
            device_code: "ABC123".into(),
            ticket: Some("not a ticket".into()),
            files: ["a.jpg", "b.jpg", "c.jpg"]
                .map(|name| FileMeta {
                    name: name.into(),
                    size: 1,
                })
                .to_vec(),
            expires_at: 0,
        };
        svc.start_receive(&auth, session, dir.path().join("dest"))
            .await
            .unwrap();

        let listed = serde_json::to_value(svc.list_transfers()).unwrap();
        assert_eq!(listed[0]["fileCount"], 3);
        assert_eq!(listed[0]["firstFile"], "a.jpg");
        assert!(listed[0].get("files").is_none(), "{listed}");
    }

    #[tokio::test]
    async fn a_send_is_listed_before_its_files_are_prepared() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _rx) = ShareService::new(dir.path().to_path_buf());
        let auth = CloudAuthClient::new("http://127.0.0.1:1".into(), Some("tok".into()));
        let mut listed = Vec::new();
        svc.start_send(&auth, Vec::new(), || listed = svc.list_transfers())
            .await
            .unwrap_err();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].status, ShareStatus::Preparing);
    }

    #[tokio::test]
    async fn cancelling_a_send_while_it_is_prepared_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _rx) = ShareService::new(dir.path().to_path_buf());
        let auth = CloudAuthClient::new("http://127.0.0.1:1".into(), Some("tok".into()));
        let cancel = || svc.transfers.lock().unwrap()[0].status = ShareStatus::Cancelled;
        let remove = || svc.transfers.lock().unwrap().clear();
        for stop in [&cancel as &dyn Fn(), &remove] {
            let sent = svc.start_send(&auth, Vec::new(), stop).await.unwrap();
            assert_eq!(sent.status, ShareStatus::Cancelled);
        }
    }

    #[tokio::test]
    async fn start_receive_aborts_immediately_on_terminal_4xx() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            hits_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            let body = r#"{"error":"Share expired"}"#;
            let resp = format!(
                "HTTP/1.1 410 Gone\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes()).await;
            let _ = s.shutdown().await;
        });

        let dir = tempfile::tempdir().unwrap();
        let (svc, _rx) = ShareService::new(dir.path().to_path_buf());
        let auth = CloudAuthClient::new(format!("http://{addr}"), Some("tok".into()));
        let session = ResolvedShareSession {
            share_id: "sid1".into(),
            device_code: "ABC123".into(),
            ticket: None,
            files: Vec::new(),
            expires_at: 0,
        };
        let err = svc
            .start_receive(&auth, session, dir.path().to_path_buf())
            .await
            .unwrap_err();
        server.await.unwrap();
        assert_eq!(err, "Share expired");
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
