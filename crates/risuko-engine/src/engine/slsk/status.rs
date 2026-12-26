use risuko_slsk::{DownloadPhase, UploadState};
use serde_json::{json, Value};

use super::{credentials, SlskRuntime};
use crate::engine::options::EngineOptions;

impl SlskRuntime {
    fn download_phases_json(&self) -> Vec<Value> {
        let mut items: Vec<(String, String, DownloadPhase)> = self
            .phases
            .lock()
            .iter()
            .map(|(gid, (uri, phase))| {
                let phase = *phase
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                (gid.clone(), uri.clone(), phase)
            })
            .collect();
        items.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        items
            .into_iter()
            .map(|(_, uri, phase)| {
                json!({ "uri": uri, "phase": phase_name(phase), "queuePosition": match phase {
                    DownloadPhase::Queued(place) => json!(place),
                    _ => Value::Null,
                }})
            })
            .collect()
    }

    pub async fn status(&self, options: &EngineOptions) -> Value {
        let counts = self.shares.counts();
        let enabled = options.slsk_enabled();
        let transfers = self.download_phases_json();
        let has_password = credentials::has_password().await;
        let mut status = json!({
            "enabled": enabled,
            "username": options.slsk_username(),
            "server": options.slsk_server(),
            "hasPassword": has_password,
            "sharing": enabled && options.slsk_share_enabled(),
            "sharedFiles": if enabled { counts.files } else { 0 },
            "sharedFolders": if enabled { counts.folders } else { 0 },
            "unreadableShares": if enabled { counts.unreadable } else { 0 },
            "uploadSlots": options.slsk_upload_slots(),
            "state": if enabled { "idle" } else { "disabled" },
            "uploads": [],
            "downloads": transfers,
        });
        if !enabled {
            return status;
        }
        let Some(map) = status.as_object_mut() else {
            return status;
        };
        let Ok(live) = self.live.try_lock() else {
            map.insert("state".into(), "connecting".into());
            return status;
        };
        if let Some((_, _, message)) = &live.failed {
            map.insert("state".into(), "error".into());
            map.insert("error".into(), message.clone().into());
        }
        if let Some(session) = live.session.as_ref().filter(|session| session.is_alive()) {
            map.insert("state".into(), "online".into());
            map.remove("error");
            map.insert("listenPort".into(), json!(session.listening_port()));
            map.insert("listenError".into(), json!(session.listen_error()));
            let uploads: Vec<Value> = session
                .uploads()
                .into_iter()
                .map(|upload| {
                    json!({
                        "username": upload.username,
                        "path": upload.path,
                        "size": upload.size,
                        "sent": upload.sent,
                        "speed": upload.speed,
                        "queuePosition": match upload.state {
                            UploadState::Queued(place) => json!(place),
                            UploadState::Active => Value::Null,
                        },
                    })
                })
                .collect();
            map.insert("uploads".into(), uploads.into());
        } else if let Some(session) = &live.session {
            map.insert("state".into(), "error".into());
            map.insert(
                "error".into(),
                json!(session
                    .close_reason()
                    .unwrap_or_else(|| "disconnected".into())),
            );
        }
        status
    }
}

fn phase_name(phase: DownloadPhase) -> &'static str {
    match phase {
        DownloadPhase::Connecting => "connecting",
        DownloadPhase::Queued(_) => "queued",
        DownloadPhase::Transferring => "transferring",
        DownloadPhase::Unreachable => "unreachable",
        DownloadPhase::Offline => "offline",
        DownloadPhase::Retrying => "retrying",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_download_phase_has_a_distinct_name() {
        let names: std::collections::HashSet<_> = [
            DownloadPhase::Connecting,
            DownloadPhase::Queued(Some(3)),
            DownloadPhase::Transferring,
            DownloadPhase::Unreachable,
            DownloadPhase::Offline,
            DownloadPhase::Retrying,
        ]
        .into_iter()
        .map(phase_name)
        .collect();
        assert_eq!(names.len(), 6);
    }
}
