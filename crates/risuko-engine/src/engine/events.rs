use serde_json::Value;
use tokio::sync::broadcast;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineEvent {
    DownloadStart {
        gid: String,
    },
    DownloadPause {
        gid: String,
    },
    DownloadStop {
        gid: String,
    },
    DownloadComplete {
        gid: String,
        seeded: bool,
    },
    DownloadError {
        gid: String,
    },
    BtDownloadComplete {
        gid: String,
        seeding: bool,
    },
    BtFilesChecked {
        gid: String,
        missing: u64,
        paused: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppEvent {
    Task(EngineEvent),
    TaskListChanged,
    UploadsChanged { ended: bool },
}

impl EngineEvent {
    pub fn method_name(&self) -> Option<&'static str> {
        Some(match self {
            Self::DownloadStart { .. } => "risuko.onDownloadStart",
            Self::DownloadPause { .. } => "risuko.onDownloadPause",
            Self::DownloadStop { .. } => "risuko.onDownloadStop",
            Self::DownloadComplete { .. } => "risuko.onDownloadComplete",
            Self::DownloadError { .. } => "risuko.onDownloadError",
            Self::BtDownloadComplete { .. } => "risuko.onBtDownloadComplete",
            Self::BtFilesChecked { .. } if self.downloads_again() => "risuko.onDownloadStart",
            Self::BtFilesChecked { .. } => return None,
        })
    }

    fn downloads_again(&self) -> bool {
        matches!(
            self,
            Self::BtFilesChecked {
                missing: 1..,
                paused: false,
                ..
            }
        )
    }

    pub fn gid(&self) -> &str {
        match self {
            Self::DownloadStart { gid }
            | Self::DownloadPause { gid }
            | Self::DownloadStop { gid }
            | Self::DownloadComplete { gid, .. }
            | Self::DownloadError { gid }
            | Self::BtDownloadComplete { gid, .. }
            | Self::BtFilesChecked { gid, .. } => gid,
        }
    }

    pub fn params(&self) -> Value {
        match self {
            Self::DownloadComplete { gid, seeded } => {
                serde_json::json!({ "gid": gid, "seeded": seeded })
            }
            Self::BtDownloadComplete { gid, seeding } => {
                serde_json::json!({ "gid": gid, "seeding": seeding })
            }
            Self::BtFilesChecked {
                gid,
                missing,
                paused,
            } => {
                serde_json::json!({ "gid": gid, "missing": missing, "paused": paused })
            }
            _ => serde_json::json!({ "gid": self.gid() }),
        }
    }

    pub fn to_notification(&self, aria2_namespace: bool) -> Option<Value> {
        let method = self.method_name()?;
        let method = if aria2_namespace {
            method.replacen("risuko.", "aria2.", 1)
        } else {
            method.to_string()
        };
        Some(serde_json::json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": [self.params()]
        }))
    }
}

#[derive(Clone)]
pub struct EventBroadcaster {
    sender: broadcast::Sender<EngineEvent>,
}

impl EventBroadcaster {
    pub fn new(capacity: usize) -> Self {
        let (sender, _) = broadcast::channel(capacity);
        Self { sender }
    }

    pub fn send(&self, event: EngineEvent) {
        let _ = self.sender.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.sender.subscribe()
    }
}

impl Default for EventBroadcaster {
    fn default() -> Self {
        Self::new(4096)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifications_carry_the_completion_flags() {
        let params =
            |event: EngineEvent| event.to_notification(false).unwrap()["params"][0].clone();
        assert_eq!(
            params(EngineEvent::DownloadComplete {
                gid: "a".into(),
                seeded: true
            }),
            serde_json::json!({ "gid": "a", "seeded": true })
        );
        assert_eq!(
            params(EngineEvent::BtDownloadComplete {
                gid: "b".into(),
                seeding: false
            }),
            serde_json::json!({ "gid": "b", "seeding": false })
        );
        assert_eq!(
            params(EngineEvent::DownloadStart { gid: "c".into() }),
            serde_json::json!({ "gid": "c" })
        );
    }

    #[test]
    fn notifications_follow_the_client_namespace() {
        let event = EngineEvent::DownloadStart { gid: "c".into() };
        assert_eq!(
            event.to_notification(false).unwrap()["method"],
            "risuko.onDownloadStart"
        );
        assert_eq!(
            event.to_notification(true).unwrap()["method"],
            "aria2.onDownloadStart"
        );
    }

    #[test]
    fn clients_hear_of_a_check_only_when_it_starts_a_download() {
        let checked = |missing, paused| EngineEvent::BtFilesChecked {
            gid: "a".into(),
            missing,
            paused,
        };
        assert_eq!(
            checked(9, false).method_name(),
            Some("risuko.onDownloadStart")
        );
        assert_eq!(checked(9, true).method_name(), None);
        assert_eq!(checked(0, false).method_name(), None);
        assert!(checked(0, false).to_notification(true).is_none());
    }
}
